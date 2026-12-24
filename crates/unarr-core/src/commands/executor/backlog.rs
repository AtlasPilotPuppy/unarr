//! The backlog search's run (`commands::backlog` decides what is due): the
//! units of the plan searched one after the other through the
//! applications' own bulk searches, as scheduled searches, until the
//! count is reached, the plan is done, or no indexer is left enabled for
//! automatic search.

use std::collections::HashSet;

use chrono::{DateTime, Utc};

use super::{Event, Runtime};
use crate::commands::backlog::{self, Unit};
use crate::indexers::Purpose;
use crate::search::Trigger;
use crate::store;
use crate::sync::Recover;

/// Why a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Count,
    Done,
    NoIndexer,
}

impl Stop {
    fn as_str(self) -> &'static str {
        match self {
            Stop::Count => "the count for the run was reached",
            Stop::Done => "nothing else is due",
            Stop::NoIndexer => "no indexer is enabled for automatic search",
        }
    }
}

/// How many of the skipped items the log line names.
const SKIPPED_NAMED: usize = 5;

/// The run's log line: what it searched, skipped and why it stopped.
fn summary(
    searched: &[String],
    unanswered: &[String],
    skipped: &[String],
    left: usize,
    stop: Stop,
) -> String {
    let list = |labels: &[String]| {
        if labels.is_empty() {
            String::new()
        } else {
            format!(" ({})", labels.join(", "))
        }
    };
    let mut message = format!("Backlog search: {} searched{}", searched.len(), list(searched));
    if !unanswered.is_empty() {
        message.push_str(&format!(
            ", {} reached no indexer and wait{}",
            unanswered.len(),
            list(unanswered)
        ));
    }
    if !skipped.is_empty() {
        // These are never stamped and come back at every run: the first
        // few named, the rest counted.
        let named: Vec<String> = skipped.iter().take(SKIPPED_NAMED).cloned().collect();
        let more = if skipped.len() > SKIPPED_NAMED {
            ", …"
        } else {
            ""
        };
        message.push_str(&format!(
            ", {} skipped: no indexer matches their tags ({}{more})",
            skipped.len(),
            named.join(", ")
        ));
    }
    message.push_str(&format!(". Stopped: {}", stop.as_str()));
    if left > 0 && stop != Stop::Done {
        message.push_str(&format!("; {left} more due"));
    }
    message.push('.');
    message
}

impl Runtime {
    /// `BacklogSearch`: a few of the wanted items searched, the missing
    /// ones first, then the cutoff-unmet ones.
    pub(super) async fn backlog_search(&self, id: i64) -> anyhow::Result<()> {
        let settings = backlog::settings(self.personality);
        if !settings.enabled() {
            // A command stored while it was on, restored after it was
            // turned off.
            self.progress(id, "Backlog search is off".into());
            return Ok(());
        }
        let count = settings.count;
        let now = self.now();
        let excluded = self.backlog_excluded(now).await?;
        let personality = self.personality;
        let (missing, cutoff_unmet) = self
            .db
            .call(move |conn| match personality {
                crate::Personality::Radarr => backlog::radarr_items(conn, now, &excluded),
                crate::Personality::Lidarr => backlog::lidarr_items(conn, now, &excluded),
                _ => backlog::sonarr_items(conn, now, &excluded),
            })
            .await?;
        let tried = self.backlog_tried.lock().recover().clone();
        let plan = backlog::plan(missing, cutoff_unmet, &tried, now);
        let total = plan.len();
        let (mut searched, mut unanswered, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
        let mut stop = Stop::Done;
        for unit in plan {
            if searched.len() + unanswered.len() >= count {
                stop = Stop::Count;
                break;
            }
            // Indexers in back-off are left out: when none is left, the
            // rest would reach nothing and wait a week for it.
            let indexers = self
                .indexers
                .enabled_for(Purpose::AutomaticSearch, self.now())
                .await?;
            if indexers.is_empty() {
                stop = Stop::NoIndexer;
                break;
            }
            if !indexers
                .iter()
                .any(|d| crate::indexers::tags_fit(&d.tags, &unit.tags))
            {
                skipped.push(unit.label);
                continue;
            }
            let before = self.backlog_stamps(&unit.ids).await?;
            self.backlog_search_unit(id, &unit).await?;
            let after = self.backlog_stamps(&unit.ids).await?;
            if after.iter().zip(&before).any(|(a, b)| a.is_some() && a != b) {
                searched.push(format!("{} ({})", unit.label, unit.list.as_str()));
                continue;
            }
            // No indexer took the search: kept aside for a week, unless
            // none is left at all, which stops the run.
            if self
                .indexers
                .enabled_for(Purpose::AutomaticSearch, self.now())
                .await?
                .is_empty()
            {
                stop = Stop::NoIndexer;
                break;
            }
            let mut tried = self.backlog_tried.lock().recover();
            for item in &unit.ids {
                tried.insert(*item, now);
            }
            drop(tried);
            unanswered.push(unit.label);
        }
        let left = total - searched.len() - unanswered.len() - skipped.len();
        self.progress(id, summary(&searched, &unanswered, &skipped, left, stop));
        Ok(())
    }

    /// The items the queue holds, tracked downloads and pending releases
    /// alike: *Search All* leaves them out, and so does the backlog.
    async fn backlog_excluded(&self, now: DateTime<Utc>) -> anyhow::Result<HashSet<i64>> {
        let mut ids: HashSet<i64> = HashSet::new();
        if let Some(side) = &self.movies {
            ids.extend(
                side.downloads
                    .queue()
                    .iter()
                    .filter_map(|q| q.movie.as_ref().map(|m| m.id)),
            );
            let pending = self
                .db
                .call(move |conn| crate::movies::downloads::pending::pending_queue(conn, now))
                .await?;
            ids.extend(pending.iter().filter_map(|q| q.movie.as_ref().map(|m| m.id)));
        } else if let Some(side) = &self.music {
            ids.extend(side.downloads.queue().iter().filter_map(|q| q.album_id));
            let pending = self
                .db
                .call(move |conn| crate::music::downloads::pending::pending_queue(conn, now))
                .await?;
            ids.extend(pending.iter().filter_map(|q| q.album_id));
        } else {
            ids.extend(self.queued_episode_ids());
            let pending = self
                .db
                .call(move |conn| crate::downloads::pending::pending_queue(conn, now))
                .await?;
            ids.extend(pending.iter().filter_map(|q| q.episode.as_ref().map(|e| e.id)));
        }
        Ok(ids)
    }

    /// The `lastSearchTime` of the unit's items, in the order of `ids`.
    async fn backlog_stamps(&self, ids: &[i64]) -> anyhow::Result<Vec<Option<DateTime<Utc>>>> {
        let wanted = ids.to_vec();
        let personality = self.personality;
        let stamps: Vec<(i64, Option<DateTime<Utc>>)> = self
            .db
            .call(move |conn| {
                Ok(match personality {
                    crate::Personality::Radarr => crate::movies::store::movies_by_ids(conn, &wanted)?
                        .into_iter()
                        .map(|m| (m.id, m.last_search_time))
                        .collect(),
                    crate::Personality::Lidarr => crate::music::store::albums_by_ids(conn, &wanted)?
                        .into_iter()
                        .map(|a| {
                            (
                                a.id,
                                a.last_search_time.as_deref().and_then(crate::time::parse_utc),
                            )
                        })
                        .collect(),
                    _ => store::episodes::list_episodes_by_ids(conn, &wanted)?
                        .into_iter()
                        .map(|e| (e.id, e.last_search_time))
                        .collect(),
                })
            })
            .await?;
        Ok(ids
            .iter()
            .map(|id| stamps.iter().find(|(i, _)| i == id).and_then(|(_, t)| *t))
            .collect())
    }

    /// One unit searched through its application's bulk search, as a
    /// scheduled search, never a user-invoked one.
    async fn backlog_search_unit(&self, id: i64, unit: &Unit) -> anyhow::Result<()> {
        let clock = || self.now();
        let progress = |message: String| self.progress(id, message);
        let ids = unit.ids.clone();
        if let Some(side) = &self.movies {
            let movies = self
                .db
                .call(move |conn| crate::movies::store::movies_by_ids(conn, &ids))
                .await?;
            let outcome =
                crate::movies::commands::search_bulk(side, movies, false, &clock, &progress).await?;
            if outcome.pending_changed {
                self.emit(Event::QueueUpdated);
            }
        } else if let Some(side) = &self.music {
            let albums = self
                .db
                .call(move |conn| crate::music::store::albums_by_ids(conn, &ids))
                .await?;
            let outcome = crate::music::commands::search_bulk(side, albums, false, &clock, &progress).await?;
            if outcome.pending_changed {
                self.emit(Event::QueueUpdated);
            }
        } else {
            let episodes = self
                .db
                .call(move |conn| store::episodes::list_episodes_by_ids(conn, &ids))
                .await?;
            let trigger = Trigger {
                user_invoked: false,
                interactive: false,
            };
            self.search_bulk(id, episodes, true, trigger).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_line_says_what_was_searched_skipped_and_why_the_run_stopped() {
        let line = summary(
            &["Lamb (2021) (missing)".into()],
            &["Soho (2021)".into()],
            &["Tagged (2020)".into()],
            4,
            Stop::Count,
        );
        assert_eq!(
            line,
            "Backlog search: 1 searched (Lamb (2021) (missing)), 1 reached no indexer and wait (Soho (2021)), \
             1 skipped: no indexer matches their tags (Tagged (2020)). Stopped: the count for the run was reached; \
             4 more due."
        );
        assert_eq!(
            summary(&[], &[], &[], 0, Stop::Done),
            "Backlog search: 0 searched. Stopped: nothing else is due."
        );
    }

    #[test]
    fn the_log_line_names_a_few_of_the_skipped_items() {
        let skipped: Vec<String> = (1..=8).map(|i| format!("S{i}")).collect();
        let line = summary(&[], &[], &skipped, 0, Stop::Done);
        assert_eq!(
            line,
            "Backlog search: 0 searched, 8 skipped: no indexer matches their tags (S1, S2, S3, S4, S5, …). \
             Stopped: nothing else is due."
        );
    }
}
