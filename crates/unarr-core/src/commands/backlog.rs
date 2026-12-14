//! The backlog search: a task of Unarr's own, on by default, that
//! searches a few of the missing and cutoff-unmet items at each run, so
//! that what the RSS feeds never brought is found without anyone pressing
//! *Search All*, and without the burst of requests *Search All* makes.
//!
//! What is here is what the run decides without searching: the settings,
//! which items are due and in which order. The run itself, which calls the
//! applications' bulk searches one item (one Sonarr season group) at a
//! time, is `executor::backlog`.

use std::collections::{HashMap, HashSet};
use std::sync::RwLock;

use chrono::{DateTime, Duration, Utc};
use rusqlite::Connection;

use crate::model::Episode;
use crate::Personality;

/// The task's type name, as the scheduled tasks table keys it. The
/// originals' UIs show it as *Backlog Search* and post `BacklogSearch`
/// back to `/command` when it is run by hand.
pub const TYPE_NAME: &str = "Unarr.BacklogSearchCommand";

/// The same item is not searched again within this long.
pub const REPEAT_AFTER: Duration = Duration::days(7);

/// After Unarr starts, the first run waits at least this long, even when
/// the task is overdue: the start-up work (RSS sync, the downloads'
/// refresh, the health checks) comes first.
pub const START_DELAY: Duration = Duration::minutes(15);

/// The daemon's default interval, when `UNARR_<APP>_BACKLOG_MINUTES` is
/// not given: one run a day.
pub const DEFAULT_MINUTES: u32 = 1440;

/// The daemon's default searches per run, when `UNARR_<APP>_BACKLOG_COUNT`
/// is not given: one item a day, about one request of each indexer's daily
/// quota per application.
pub const DEFAULT_COUNT: u32 = 1;

/// The settings of one application's backlog search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Minutes between runs; 0 turns the task off.
    pub minutes: i64,
    /// Searches per run: a movie, an album or a Sonarr season group each.
    pub count: usize,
}

/// Off: what an application gets when the daemon set nothing (the tests,
/// the replays, Prowlarr). The daemon's defaults are [`DEFAULT_MINUTES`]
/// and [`DEFAULT_COUNT`].
impl Default for Settings {
    fn default() -> Settings {
        Settings {
            minutes: 0,
            count: DEFAULT_COUNT as usize,
        }
    }
}

impl Settings {
    pub fn enabled(&self) -> bool {
        self.minutes > 0 && self.count > 0
    }
}

/// The settings each application was started with.
static SETTINGS: RwLock<Vec<(Personality, Settings)>> = RwLock::new(Vec::new());

/// Set an application's settings, before its runtime starts (the daemon
/// reads them from its environment).
pub fn set_settings(personality: Personality, settings: Settings) {
    let mut all = SETTINGS.write().unwrap_or_else(|e| e.into_inner());
    all.retain(|(p, _)| *p != personality);
    all.push((personality, settings));
}

/// An application's settings: off unless set. Prowlarr has none.
pub fn settings(personality: Personality) -> Settings {
    if !applies_to(personality) {
        return Settings::default();
    }
    SETTINGS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(p, _)| *p == personality)
        .map(|(_, s)| *s)
        .unwrap_or_default()
}

/// Whether the application has a backlog to search.
pub fn applies_to(personality: Personality) -> bool {
    matches!(
        personality,
        Personality::Sonarr | Personality::Radarr | Personality::Lidarr
    )
}

/// How far apart the applications' runs are kept, so that three apps
/// started together do not search in the same tick: Sonarr first, Radarr
/// five minutes on, Lidarr ten.
pub fn offset(personality: Personality) -> Duration {
    match personality {
        Personality::Radarr => Duration::minutes(5),
        Personality::Lidarr => Duration::minutes(10),
        _ => Duration::zero(),
    }
}

/// When a newly registered task counts as last run: at the start, moved
/// on by the application's offset, so that each app's runs keep their own
/// minute in the same order as at the start (Sonarr, Radarr, Lidarr).
pub fn first_last_run(personality: Personality, now: DateTime<Utc>) -> DateTime<Utc> {
    now + offset(personality)
}

/// Whether a due run is held back: before the start delay, plus the
/// application's offset, has passed since Unarr started.
pub fn held_at_start(personality: Personality, started_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now < started_at + START_DELAY + offset(personality)
}

/// Which list an item comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List {
    Missing,
    CutoffUnmet,
}

impl List {
    pub fn as_str(self) -> &'static str {
        match self {
            List::Missing => "missing",
            List::CutoffUnmet => "cutoff unmet",
        }
    }
}

/// One item of a wanted list: an episode, a movie or an album.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// The episode's, movie's or album's id.
    pub id: i64,
    /// What it is searched with: a Sonarr episode's series and season;
    /// for a movie or an album, its own id.
    pub group: (i64, i64),
    /// How the run's log line names it.
    pub label: String,
    pub last_search: Option<DateTime<Utc>>,
    /// The tags of its series, movie or artist, which pick the indexers.
    pub tags: Vec<i64>,
}

/// One search: a movie, an album, or a Sonarr season group (the missing
/// episodes of one season, searched together).
#[derive(Debug, Clone, PartialEq)]
pub struct Unit {
    pub list: List,
    pub ids: Vec<i64>,
    pub label: String,
    /// The oldest last search of its items; `None` when one was never
    /// searched.
    pub last_search: Option<DateTime<Utc>>,
    pub tags: Vec<i64>,
}

/// An item's last search, counting the runs that tried it and could not
/// search it (`tried`): a search that reached no indexer writes no
/// `lastSearchTime`, and such an item would otherwise come first on every
/// run.
fn effective_last_search(item: &Item, tried: &HashMap<i64, DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (item.last_search, tried.get(&item.id).copied()) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// The units of one list: the items searched within [`REPEAT_AFTER`]
/// left out, the rest grouped, the never-searched first, then the one
/// searched longest ago.
fn units_of(
    list: List,
    items: Vec<Item>,
    tried: &HashMap<i64, DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Vec<Unit> {
    let mut units: Vec<((i64, i64), Unit)> = Vec::new();
    for item in items {
        let last = effective_last_search(&item, tried);
        if last.is_some_and(|t| t > now - REPEAT_AFTER) {
            continue;
        }
        match units.iter_mut().find(|(g, _)| *g == item.group) {
            Some((_, unit)) => {
                unit.ids.push(item.id);
                unit.last_search = match (unit.last_search, last) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    _ => None,
                };
            }
            None => units.push((
                item.group,
                Unit {
                    list,
                    ids: vec![item.id],
                    label: item.label,
                    last_search: last,
                    tags: item.tags,
                },
            )),
        }
    }
    let mut units: Vec<Unit> = units.into_iter().map(|(_, u)| u).collect();
    // `None` sorts first: never searched comes before any date.
    units.sort_by_key(|u| u.last_search);
    units
}

/// What a run may search, in order: the missing list first, then the
/// cutoff-unmet one; an item already in the first is not taken again from
/// the second.
pub fn plan(
    missing: Vec<Item>,
    cutoff_unmet: Vec<Item>,
    tried: &HashMap<i64, DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Vec<Unit> {
    let missing_ids: HashSet<i64> = missing.iter().map(|i| i.id).collect();
    let mut out = units_of(List::Missing, missing, tried, now);
    let cutoff_unmet = cutoff_unmet
        .into_iter()
        .filter(|i| !missing_ids.contains(&i.id))
        .collect();
    out.extend(units_of(List::CutoffUnmet, cutoff_unmet, tried, now));
    out
}

/// Sonarr's lists: the aired missing episodes of monitored series, and
/// the cutoff-unmet ones, without `excluded` (the queue and the pending
/// releases); grouped by series and season.
pub fn sonarr_items(
    conn: &Connection,
    now: DateTime<Utc>,
    excluded: &HashSet<i64>,
) -> anyhow::Result<(Vec<Item>, Vec<Item>)> {
    let paging = crate::store::paging::Paging {
        page: 1,
        page_size: 1_000_000,
        sort_key: "id".into(),
        descending: false,
    };
    let missing = crate::store::episodes::missing_episodes(conn, &paging, true, now)?.0;
    let cutoff = sonarr_cutoff_unmet(conn, None, true)?;
    let series: HashMap<i64, crate::model::Series> = crate::store::series::list(conn)?
        .into_iter()
        .map(|s| (s.id, s))
        .collect();
    let items = |episodes: Vec<Episode>| -> Vec<Item> {
        episodes
            .into_iter()
            .filter(|e| !excluded.contains(&e.id))
            .map(|e| {
                let s = series.get(&e.series_id);
                Item {
                    id: e.id,
                    group: (e.series_id, e.season_number),
                    label: format!(
                        "{} season {}",
                        s.map(|s| s.title.as_str()).unwrap_or("?"),
                        e.season_number
                    ),
                    last_search: e.last_search_time,
                    tags: s.map(|s| s.tags.clone()).unwrap_or_default(),
                }
            })
            .collect()
    };
    Ok((items(missing), items(cutoff)))
}

/// Sonarr's cutoff-unmet episodes (`wanted/cutoff`), of one series or of
/// all, in id order.
pub(crate) fn sonarr_cutoff_unmet(
    conn: &Connection,
    series_id: Option<i64>,
    monitored: bool,
) -> anyhow::Result<Vec<Episode>> {
    let profiles = crate::store::catalog::list_quality_profiles(conn)?;
    let ids: Vec<i64> = crate::store::episodes::cutoff_rows(conn, monitored)?
        .into_iter()
        .filter(|r| series_id.is_none_or(|id| r.series_id == id))
        .filter(|r| {
            profiles
                .iter()
                .find(|p| p.id == r.quality_profile_id)
                .is_some_and(|p| crate::profile::qualities_below_cutoff(p).contains(&r.quality_id))
        })
        .map(|r| r.id)
        .collect();
    // In id order; only the episodes below the cutoff are read in full.
    crate::store::episodes::list_episodes_by_ids(conn, &ids)
}

/// Radarr's lists: the monitored movies without a file, and those whose
/// file is below the cutoff, each only once it is available (its minimum
/// availability plus `AvailabilityDelay`), without `excluded`.
pub fn radarr_items(
    conn: &Connection,
    now: DateTime<Utc>,
    excluded: &HashSet<i64>,
) -> anyhow::Result<(Vec<Item>, Vec<Item>)> {
    let delay = crate::movies::commands::availability_delay(conn)?;
    let below_cutoff = crate::movies::commands::below_cutoff(conn)?;
    let (mut missing, mut cutoff) = (Vec::new(), Vec::new());
    for movie in crate::movies::store::list_movies(conn)? {
        if !movie.monitored
            || excluded.contains(&movie.id)
            || !crate::movies::availability::is_available(&movie, now, delay)
        {
            continue;
        }
        let item = Item {
            id: movie.id,
            group: (movie.id, 0),
            label: format!("{} ({})", movie.metadata.title, movie.metadata.year),
            last_search: movie.last_search_time,
            tags: movie.tags.clone(),
        };
        if movie.movie_file_id == 0 {
            missing.push(item);
        } else if below_cutoff(&movie) {
            cutoff.push(item);
        }
    }
    Ok((missing, cutoff))
}

/// Lidarr's lists: the monitored albums of monitored artists with a
/// missing track, and those with a file below the cutoff, each only once
/// released, without `excluded`.
pub fn lidarr_items(
    conn: &Connection,
    now: DateTime<Utc>,
    excluded: &HashSet<i64>,
) -> anyhow::Result<(Vec<Item>, Vec<Item>)> {
    let excluded_ids: Vec<i64> = excluded.iter().copied().collect();
    let artists: HashMap<i64, crate::music::store::Artist> = crate::music::store::list_artists(conn)?
        .into_iter()
        .map(|a| (a.id, a))
        .collect();
    let items = |albums: Vec<crate::music::store::Album>| -> Vec<Item> {
        albums
            .into_iter()
            // The missing list filters on the release date already; the
            // cutoff one does not, in Lidarr as here.
            .filter(|a| {
                a.release_date
                    .as_deref()
                    .and_then(crate::time::parse_utc)
                    .is_some_and(|d| d <= now)
            })
            .map(|a| Item {
                id: a.id,
                group: (a.id, 0),
                label: a.title.clone(),
                last_search: a.last_search_time.as_deref().and_then(crate::time::parse_utc),
                tags: artists
                    .get(&a.artist_id)
                    .map(|artist| artist.tags.clone())
                    .unwrap_or_default(),
            })
            .collect()
    };
    let missing = crate::music::commands::wanted_albums(conn, &excluded_ids, None, false, now)?;
    let cutoff = crate::music::commands::wanted_albums(conn, &excluded_ids, None, true, now)?;
    Ok((items(missing), items(cutoff)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap()
    }

    fn item(id: i64, group: (i64, i64), last: Option<i64>) -> Item {
        Item {
            id,
            group,
            label: format!("item {id}"),
            last_search: last.map(|days| now() - Duration::days(days)),
            tags: vec![],
        }
    }

    #[test]
    fn a_plan_takes_the_never_searched_first_and_skips_the_last_seven_days() {
        let missing = vec![
            item(1, (1, 0), Some(10)),
            item(2, (2, 0), None),
            item(3, (3, 0), Some(3)),
            item(4, (4, 0), Some(30)),
        ];
        let cutoff = vec![item(5, (5, 0), None), item(6, (6, 0), Some(8))];
        let plan = plan(missing, cutoff, &HashMap::new(), now());
        let order: Vec<(List, Vec<i64>)> = plan.iter().map(|u| (u.list, u.ids.clone())).collect();
        assert_eq!(
            order,
            vec![
                (List::Missing, vec![2]),
                (List::Missing, vec![4]),
                (List::Missing, vec![1]),
                // Missing before cutoff unmet, whatever their dates.
                (List::CutoffUnmet, vec![5]),
                (List::CutoffUnmet, vec![6]),
            ],
            "item 3, searched three days ago, waits"
        );
    }

    #[test]
    fn sonarr_episodes_are_searched_by_season_ordered_by_the_oldest() {
        let missing = vec![
            item(10, (1, 1), Some(20)),
            item(11, (1, 1), Some(9)),
            item(12, (1, 2), Some(15)),
            item(13, (2, 1), None),
            item(14, (2, 1), Some(40)),
            // Searched yesterday: not in its season's group.
            item(15, (1, 2), Some(1)),
        ];
        let plan = plan(missing, vec![], &HashMap::new(), now());
        let groups: Vec<Vec<i64>> = plan.iter().map(|u| u.ids.clone()).collect();
        assert_eq!(groups, vec![vec![13, 14], vec![10, 11], vec![12]]);
        assert_eq!(plan[0].last_search, None);
        assert_eq!(plan[1].last_search, Some(now() - Duration::days(20)));
    }

    #[test]
    fn an_item_tried_and_not_searched_waits_like_a_searched_one() {
        let missing = vec![item(1, (1, 0), None), item(2, (2, 0), None)];
        let mut tried = HashMap::new();
        tried.insert(1, now() - Duration::hours(1));
        let plan_now = plan(missing.clone(), vec![], &tried, now());
        assert_eq!(plan_now.iter().map(|u| u.ids[0]).collect::<Vec<_>>(), vec![2]);
        // A week on, it is due again.
        let later = plan(missing, vec![], &tried, now() + Duration::days(7));
        assert_eq!(later.iter().map(|u| u.ids[0]).collect::<Vec<_>>(), vec![2, 1]);
    }

    #[test]
    fn an_album_in_both_lists_is_taken_once() {
        let plan = plan(
            vec![item(7, (7, 0), None)],
            vec![item(7, (7, 0), None), item(8, (8, 0), None)],
            &HashMap::new(),
            now(),
        );
        assert_eq!(
            plan.iter().map(|u| (u.list, u.ids[0])).collect::<Vec<_>>(),
            vec![(List::Missing, 7), (List::CutoffUnmet, 8)]
        );
    }

    #[test]
    fn the_start_delay_and_the_offsets_keep_the_apps_apart() {
        let start = now();
        for (p, minutes) in [
            (Personality::Sonarr, 15),
            (Personality::Radarr, 20),
            (Personality::Lidarr, 25),
        ] {
            assert!(held_at_start(
                p,
                start,
                start + Duration::minutes(minutes) - Duration::seconds(1)
            ));
            assert!(!held_at_start(p, start, start + Duration::minutes(minutes)));
        }
        assert_eq!(
            first_last_run(Personality::Radarr, start),
            start + Duration::minutes(5)
        );
        assert_eq!(
            first_last_run(Personality::Lidarr, start),
            start + Duration::minutes(10)
        );
        assert_eq!(first_last_run(Personality::Sonarr, start), start);
        use crate::indexers::tags_fit;
        assert!(tags_fit(&[], &[1]));
        assert!(tags_fit(&[1, 2], &[2]));
        assert!(!tags_fit(&[1], &[2]));
        assert!(!tags_fit(&[1], &[]));
    }

    #[test]
    fn prowlarr_has_no_backlog() {
        assert!(!applies_to(Personality::Prowlarr));
        assert!(!settings(Personality::Prowlarr).enabled());
        assert!(!Settings::default().enabled());
        assert!(!Settings {
            minutes: 60,
            count: 0
        }
        .enabled());
    }
}
