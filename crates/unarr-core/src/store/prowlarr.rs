//! Prowlarr's own tables: its history of queries and grabs, the app sync
//! profiles, the mapping of its indexers to the applications' and the
//! versions of the definitions; and the cookies an indexer's login left in
//! its status row.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use rusqlite::{named_params, params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::model::ProviderKind;
use crate::time;

/// `HistoryEventType`: what a history row records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistoryEventType {
    Unknown,
    ReleaseGrabbed,
    IndexerQuery,
    IndexerRss,
    IndexerAuth,
    IndexerInfo,
}

impl HistoryEventType {
    /// The number the original stores and filters on.
    pub fn from_number(n: i64) -> HistoryEventType {
        match n {
            1 => HistoryEventType::ReleaseGrabbed,
            2 => HistoryEventType::IndexerQuery,
            3 => HistoryEventType::IndexerRss,
            4 => HistoryEventType::IndexerAuth,
            5 => HistoryEventType::IndexerInfo,
            _ => HistoryEventType::Unknown,
        }
    }

    pub fn number(self) -> i64 {
        match self {
            HistoryEventType::Unknown => 0,
            HistoryEventType::ReleaseGrabbed => 1,
            HistoryEventType::IndexerQuery => 2,
            HistoryEventType::IndexerRss => 3,
            HistoryEventType::IndexerAuth => 4,
            HistoryEventType::IndexerInfo => 5,
        }
    }

    /// The API's spelling, the enum's name in camel case.
    pub fn as_str(self) -> &'static str {
        match self {
            HistoryEventType::Unknown => "unknown",
            HistoryEventType::ReleaseGrabbed => "releaseGrabbed",
            HistoryEventType::IndexerQuery => "indexerQuery",
            HistoryEventType::IndexerRss => "indexerRss",
            HistoryEventType::IndexerAuth => "indexerAuth",
            HistoryEventType::IndexerInfo => "indexerInfo",
        }
    }

    /// A query's `eventType`, as ASP.NET binds an enum: its number or its
    /// name in any case.
    pub fn parse(s: &str) -> Option<HistoryEventType> {
        if let Ok(n) = s.trim().parse::<i64>() {
            return Some(HistoryEventType::from_number(n));
        }
        [
            HistoryEventType::Unknown,
            HistoryEventType::ReleaseGrabbed,
            HistoryEventType::IndexerQuery,
            HistoryEventType::IndexerRss,
            HistoryEventType::IndexerAuth,
            HistoryEventType::IndexerInfo,
        ]
        .into_iter()
        .find(|e| e.as_str().eq_ignore_ascii_case(s.trim()))
    }
}

/// A row of Prowlarr's `History`. `date` is kept as stored, with seven
/// decimals ([`history_date`]); `data` is the original's string map.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryRow {
    pub id: i64,
    pub indexer_id: i64,
    pub date: String,
    pub data: BTreeMap<String, String>,
    pub event_type: Option<i64>,
    pub download_id: Option<String>,
    pub successful: bool,
}

impl HistoryRow {
    pub fn event(&self) -> HistoryEventType {
        HistoryEventType::from_number(self.event_type.unwrap_or(0))
    }

    /// The instant, to the second, as the API writes it.
    pub fn instant(&self) -> Option<DateTime<Utc>> {
        time::parse_utc_precise(&self.date).or_else(|| time::parse_utc(&self.date))
    }

    /// A value of `data`, its key matched as the original's
    /// case-insensitive dictionary matches it.
    pub fn data_value(&self, key: &str) -> Option<&str> {
        self.data
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
}

/// A date as `history.date` keeps it: UTC with seven decimals, so that
/// text order is time order.
pub fn history_date(t: DateTime<Utc>) -> String {
    // .NET's ticks: seven decimals (chrono writes three, six or nine).
    let nanos = t.format("%Y-%m-%dT%H:%M:%S%.9f").to_string();
    format!("{}Z", &nanos[..nanos.len() - 2])
}

/// The original's text for a date (`2026-12-01 19:22:25.1234567Z`, with
/// any number of decimals or none) as `history.date` keeps it.
pub fn normalize_history_date(s: &str) -> Option<String> {
    let t = time::parse_utc_precise(s).or_else(|| time::parse_utc(s))?;
    Some(history_date(t))
}

pub fn insert_history(conn: &Connection, h: &HistoryRow) -> anyhow::Result<()> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO history (id, indexer_id, date, data, event_type, download_id, successful)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    stmt.execute(params![
        h.id,
        h.indexer_id,
        h.date,
        serde_json::to_string(&h.data)?,
        h.event_type,
        h.download_id,
        h.successful
    ])?;
    Ok(())
}

/// A new row, numbered by the table (`HistoryRepository.Insert`).
pub fn append_history(conn: &Connection, h: &HistoryRow) -> anyhow::Result<i64> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO history (indexer_id, date, data, event_type, download_id, successful)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    stmt.execute(params![
        h.indexer_id,
        h.date,
        serde_json::to_string(&h.data)?,
        h.event_type,
        h.download_id,
        h.successful
    ])?;
    Ok(conn.last_insert_rowid())
}

/// A row that asked the indexer: an answer served from the search cache
/// (`cached` 1) is not a query against the indexer's limit.
const NOT_CACHED: &str = "COALESCE(json_extract(data, '$.cached'), '0') <> '1'";

/// `HistoryRepository.CountSince`: an indexer's rows of those kinds from a
/// date on, cached answers left out.
pub fn count_history_since(
    conn: &Connection,
    indexer_id: i64,
    since: DateTime<Utc>,
    events: &[i64],
) -> anyhow::Result<i64> {
    let list = events.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    Ok(conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM history WHERE indexer_id = ?1 AND date >= ?2 AND event_type IN ({list}) AND {NOT_CACHED}"
        ),
        params![indexer_id, history_date(since)],
        |r| r.get(0),
    )?)
}

/// `HistoryRepository.FindFirstForIndexerSince`: of an indexer's newest
/// `limit` rows of those kinds from a date on, the oldest.
pub fn first_history_since(
    conn: &Connection,
    indexer_id: i64,
    since: DateTime<Utc>,
    events: &[i64],
    limit: i64,
) -> anyhow::Result<Option<HistoryRow>> {
    let list = events.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    let mut stmt = conn.prepare(&format!(
        "SELECT * FROM (SELECT * FROM history WHERE indexer_id = ?1 AND date >= ?2 AND event_type IN ({list})
         AND {NOT_CACHED} ORDER BY date DESC LIMIT ?3) ORDER BY date ASC LIMIT 1"
    ))?;
    let row = stmt
        .query_row(
            params![
                indexer_id,
                history_date(since),
                if limit > 0 { limit } else { -1 }
            ],
            history_from_row,
        )
        .optional()?;
    Ok(row)
}

/// `HistoryRepository.DeleteForIndexers`.
pub fn delete_history_of_indexers(conn: &Connection, ids: &[i64]) -> anyhow::Result<usize> {
    let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    Ok(conn.execute(&format!("DELETE FROM history WHERE indexer_id IN ({list})"), [])?)
}

/// `HistoryRepository.Cleanup`: the rows from before a date.
pub fn delete_history_before(conn: &Connection, before: DateTime<Utc>) -> anyhow::Result<usize> {
    Ok(conn.execute(
        "DELETE FROM history WHERE date <= ?1",
        params![history_date(before)],
    )?)
}

fn history_from_row(r: &Row) -> rusqlite::Result<HistoryRow> {
    let data: String = r.get("data")?;
    let data = serde_json::from_str(&data).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(HistoryRow {
        id: r.get("id")?,
        indexer_id: r.get("indexer_id")?,
        date: r.get("date")?,
        data,
        event_type: r.get("event_type")?,
        download_id: r.get("download_id")?,
        successful: r.get("successful")?,
    })
}

/// What `GET /history` filters on.
#[derive(Debug, Clone, Default)]
pub struct HistoryFilter {
    pub event_types: Vec<i64>,
    pub successful: Option<bool>,
    pub download_id: Option<String>,
    pub indexer_ids: Vec<i64>,
}

impl HistoryFilter {
    fn sql(&self) -> (String, Vec<rusqlite::types::Value>) {
        use rusqlite::types::Value;
        let mut clauses = Vec::new();
        let mut values: Vec<Value> = Vec::new();
        if !self.event_types.is_empty() {
            clauses.push(format!(
                "event_type IN ({})",
                vec!["?"; self.event_types.len()].join(",")
            ));
            values.extend(self.event_types.iter().map(|&e| Value::Integer(e)));
        }
        if let Some(ok) = self.successful {
            clauses.push("successful = ?".into());
            values.push(Value::Integer(ok as i64));
        }
        if let Some(id) = &self.download_id {
            clauses.push("download_id = ?".into());
            values.push(Value::Text(id.clone()));
        }
        if !self.indexer_ids.is_empty() {
            clauses.push(format!(
                "indexer_id IN ({})",
                vec!["?"; self.indexer_ids.len()].join(",")
            ));
            values.extend(self.indexer_ids.iter().map(|&e| Value::Integer(e)));
        }
        let clause = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        (clause, values)
    }
}

/// A page of history by date, and the count of what the filter matches.
pub fn history_page(
    conn: &Connection,
    filter: &HistoryFilter,
    descending: bool,
    offset: i64,
    limit: i64,
) -> anyhow::Result<(Vec<HistoryRow>, i64)> {
    let (clause, mut values) = filter.sql();
    let total: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM history{clause}"),
        rusqlite::params_from_iter(values.iter()),
        |r| r.get(0),
    )?;
    let direction = if descending { "DESC" } else { "ASC" };
    values.push(rusqlite::types::Value::Integer(limit));
    values.push(rusqlite::types::Value::Integer(offset));
    let mut stmt = conn.prepare(&format!(
        "SELECT * FROM history{clause} ORDER BY date {direction}, id {direction} LIMIT ? OFFSET ?"
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(values.iter()), history_from_row)?;
    let rows = rows.collect::<Result<Vec<_>, _>>()?;
    Ok((rows, total))
}

/// `HistoryRepository.Since`: the rows from a date on, oldest first.
pub fn history_since(
    conn: &Connection,
    since: DateTime<Utc>,
    event_type: Option<i64>,
) -> anyhow::Result<Vec<HistoryRow>> {
    let mut stmt = conn.prepare(
        "SELECT * FROM history WHERE date >= ?1 AND (?2 IS NULL OR event_type = ?2) ORDER BY date, id",
    )?;
    let rows = stmt.query_map(params![history_date(since), event_type], history_from_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// `HistoryRepository.GetByIndexerId`: an indexer's rows, newest first.
pub fn history_of_indexer(
    conn: &Connection,
    indexer_id: i64,
    event_type: Option<i64>,
    limit: Option<i64>,
) -> anyhow::Result<Vec<HistoryRow>> {
    let mut stmt = conn.prepare(
        "SELECT * FROM history WHERE indexer_id = ?1 AND (?2 IS NULL OR event_type = ?2)
         ORDER BY date DESC, id DESC LIMIT ?3",
    )?;
    let rows = stmt.query_map(
        params![indexer_id, event_type, limit.unwrap_or(-1)],
        history_from_row,
    )?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// `HistoryRepository.Between`: the rows between two instants, by date
/// (LINQ's stable `OrderBy` over the table's order).
pub fn history_between(
    conn: &Connection,
    start: Option<DateTime<Utc>>,
    end: DateTime<Utc>,
) -> anyhow::Result<Vec<HistoryRow>> {
    let start = start.map(history_date).unwrap_or_default();
    let mut stmt = conn.prepare("SELECT * FROM history WHERE date >= ?1 AND date <= ?2 ORDER BY date, id")?;
    let rows = stmt.query_map(params![start, history_date(end)], history_from_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// `AppSyncProfile`: which searches the applications may run through an
/// indexer, and the seeders they ask for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSyncProfile {
    pub id: i64,
    pub name: String,
    pub enable_rss: bool,
    pub enable_interactive_search: bool,
    pub enable_automatic_search: bool,
    pub minimum_seeders: i64,
}

pub fn insert_app_sync_profile(conn: &Connection, p: &AppSyncProfile) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO app_sync_profiles (id, name, enable_rss, enable_interactive_search,
            enable_automatic_search, minimum_seeders)
         VALUES (:id, :name, :rss, :interactive, :automatic, :seeders)",
        named_params! {
            ":id": p.id, ":name": p.name, ":rss": p.enable_rss,
            ":interactive": p.enable_interactive_search, ":automatic": p.enable_automatic_search,
            ":seeders": p.minimum_seeders,
        },
    )?;
    Ok(())
}

fn app_sync_profile_from_row(r: &Row) -> rusqlite::Result<AppSyncProfile> {
    Ok(AppSyncProfile {
        id: r.get("id")?,
        name: r.get("name")?,
        enable_rss: r.get("enable_rss")?,
        enable_interactive_search: r.get("enable_interactive_search")?,
        enable_automatic_search: r.get("enable_automatic_search")?,
        minimum_seeders: r.get("minimum_seeders")?,
    })
}

pub fn list_app_sync_profiles(conn: &Connection) -> anyhow::Result<Vec<AppSyncProfile>> {
    let mut stmt = conn.prepare("SELECT * FROM app_sync_profiles ORDER BY id")?;
    let rows = stmt.query_map([], app_sync_profile_from_row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn get_app_sync_profile(conn: &Connection, id: i64) -> anyhow::Result<Option<AppSyncProfile>> {
    Ok(conn
        .query_row(
            "SELECT * FROM app_sync_profiles WHERE id = ?1",
            [id],
            app_sync_profile_from_row,
        )
        .optional()?)
}

/// A new app profile: its id.
pub fn add_app_sync_profile(conn: &Connection, p: &AppSyncProfile) -> anyhow::Result<i64> {
    conn.execute(
        "INSERT INTO app_sync_profiles (name, enable_rss, enable_interactive_search,
            enable_automatic_search, minimum_seeders) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            p.name,
            p.enable_rss,
            p.enable_interactive_search,
            p.enable_automatic_search,
            p.minimum_seeders
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn update_app_sync_profile(conn: &Connection, p: &AppSyncProfile) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE app_sync_profiles SET name = ?2, enable_rss = ?3, enable_interactive_search = ?4,
            enable_automatic_search = ?5, minimum_seeders = ?6 WHERE id = ?1",
        params![
            p.id,
            p.name,
            p.enable_rss,
            p.enable_interactive_search,
            p.enable_automatic_search,
            p.minimum_seeders
        ],
    )?;
    Ok(())
}

pub fn delete_app_sync_profile(conn: &Connection, id: i64) -> anyhow::Result<()> {
    conn.execute("DELETE FROM app_sync_profiles WHERE id = ?1", [id])?;
    Ok(())
}

/// What Prowlarr puts in an empty database (`AppSyncProfileService`'s
/// start): the "Standard" profile, every search allowed.
pub fn ensure_default_app_sync_profile(conn: &Connection) -> anyhow::Result<()> {
    let any: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM app_sync_profiles)", [], |r| {
        r.get(0)
    })?;
    if !any {
        insert_app_sync_profile(
            conn,
            &AppSyncProfile {
                id: 1,
                name: "Standard".into(),
                enable_rss: true,
                enable_interactive_search: true,
                enable_automatic_search: true,
                minimum_seeders: 1,
            },
        )?;
    }
    Ok(())
}

/// `ApplicationIndexerMapping`: Prowlarr's indexer id to an application's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerMapping {
    pub id: i64,
    pub indexer_id: i64,
    pub app_id: i64,
    pub remote_indexer_id: i64,
    pub remote_indexer_name: Option<String>,
}

pub fn insert_indexer_mapping(conn: &Connection, m: &IndexerMapping) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO application_indexer_mapping (id, indexer_id, app_id, remote_indexer_id, remote_indexer_name)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![m.id, m.indexer_id, m.app_id, m.remote_indexer_id, m.remote_indexer_name],
    )?;
    Ok(())
}

pub fn list_indexer_mappings(conn: &Connection) -> anyhow::Result<Vec<IndexerMapping>> {
    let mut stmt = conn.prepare("SELECT * FROM application_indexer_mapping ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok(IndexerMapping {
            id: r.get("id")?,
            indexer_id: r.get("indexer_id")?,
            app_id: r.get("app_id")?,
            remote_indexer_id: r.get("remote_indexer_id")?,
            remote_indexer_name: r.get("remote_indexer_name")?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// `GetMappingsForApp`: an application's mappings, in the table's order.
pub fn indexer_mappings_of_app(conn: &Connection, app_id: i64) -> anyhow::Result<Vec<IndexerMapping>> {
    Ok(list_indexer_mappings(conn)?
        .into_iter()
        .filter(|m| m.app_id == app_id)
        .collect())
}

/// `AppIndexerMapService.Insert`: the new mapping's id.
pub fn add_indexer_mapping(
    conn: &Connection,
    app_id: i64,
    indexer_id: i64,
    remote_indexer_id: i64,
    remote_indexer_name: Option<&str>,
) -> anyhow::Result<i64> {
    conn.execute(
        "INSERT INTO application_indexer_mapping (indexer_id, app_id, remote_indexer_id, remote_indexer_name)
         VALUES (?1, ?2, ?3, ?4)",
        params![indexer_id, app_id, remote_indexer_id, remote_indexer_name],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn delete_indexer_mapping(conn: &Connection, id: i64) -> anyhow::Result<()> {
    conn.execute("DELETE FROM application_indexer_mapping WHERE id = ?1", [id])?;
    Ok(())
}

/// `DeleteAllForApp`: an application deleted takes its mappings along.
pub fn delete_indexer_mappings_of_app(conn: &Connection, app_id: i64) -> anyhow::Result<()> {
    conn.execute(
        "DELETE FROM application_indexer_mapping WHERE app_id = ?1",
        [app_id],
    )?;
    Ok(())
}

/// `IndexerDefinitionVersion`: the version of a definition fetched last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionVersion {
    pub id: i64,
    pub definition_id: String,
    pub file: String,
    pub sha: Option<String>,
    pub last_updated: Option<DateTime<Utc>>,
}

pub fn insert_definition_version(conn: &Connection, v: &DefinitionVersion) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO indexer_definition_versions (id, definition_id, file, sha, last_updated)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![v.id, v.definition_id, v.file, v.sha, super::ts(v.last_updated)],
    )?;
    Ok(())
}

/// The cookies an indexer's login left, kept in its status row as the
/// original's `IndexerStatus.Cookies`, with their expiry. Clearing them
/// also forgets the solver's user agents kept with them.
pub fn set_indexer_cookies(
    conn: &Connection,
    indexer_id: i64,
    cookies: Option<&str>,
    expiration: Option<DateTime<Utc>>,
) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO provider_status (kind, provider_id, cookies, cookies_expiration_date)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (kind, provider_id) DO UPDATE SET cookies = ?3, cookies_expiration_date = ?4,
             solver_user_agents = CASE WHEN ?3 IS NULL THEN NULL ELSE solver_user_agents END",
        params![
            ProviderKind::Indexer.as_str(),
            indexer_id,
            cookies,
            expiration.map(time::format_utc_precise)
        ],
    )?;
    Ok(())
}

/// The cookies an indexer keeps (`GetIndexerCookies`) and when they
/// expire.
pub fn indexer_cookies(
    conn: &Connection,
    indexer_id: i64,
) -> anyhow::Result<(Option<String>, Option<DateTime<Utc>>)> {
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT cookies, cookies_expiration_date FROM provider_status WHERE kind = ?1 AND provider_id = ?2",
            params![ProviderKind::Indexer.as_str(), indexer_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        None => (None, None),
        Some((cookies, until)) => (cookies, until.as_deref().and_then(time::parse_utc)),
    })
}

/// Not in the original (#155): the FlareSolverr solver's user agents of
/// an indexer, a JSON object host -> user agent, kept with its cookies.
pub fn set_solver_user_agents(conn: &Connection, indexer_id: i64, agents: &str) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO provider_status (kind, provider_id, solver_user_agents) VALUES (?1, ?2, ?3)
         ON CONFLICT (kind, provider_id) DO UPDATE SET solver_user_agents = ?3",
        params![ProviderKind::Indexer.as_str(), indexer_id, agents],
    )?;
    Ok(())
}

/// The solver's user agents an indexer keeps ([`set_solver_user_agents`]),
/// with the cookies they go with and their expiry.
#[derive(Debug, Default)]
pub struct SolverUserAgents {
    pub agents: Option<String>,
    pub cookies: Option<String>,
    pub cookies_expiration: Option<DateTime<Utc>>,
}

pub fn solver_user_agents(conn: &Connection, indexer_id: i64) -> anyhow::Result<SolverUserAgents> {
    let row: Option<(Option<String>, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT solver_user_agents, cookies, cookies_expiration_date FROM provider_status
             WHERE kind = ?1 AND provider_id = ?2",
            params![ProviderKind::Indexer.as_str(), indexer_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(match row {
        None => SolverUserAgents::default(),
        Some((agents, cookies, until)) => SolverUserAgents {
            agents,
            cookies,
            cookies_expiration: until.as_deref().and_then(time::parse_utc),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::Personality;
    use chrono::TimeZone;

    fn row(id: i64, indexer_id: i64, date: &str, event: i64, ok: bool) -> HistoryRow {
        HistoryRow {
            id,
            indexer_id,
            date: normalize_history_date(date).unwrap(),
            data: BTreeMap::from([("source".to_string(), "Sonarr".to_string())]),
            event_type: Some(event),
            download_id: None,
            successful: ok,
        }
    }

    #[test]
    fn dates_of_one_second_sort_as_the_original_sorts_them() {
        assert_eq!(
            normalize_history_date("2026-12-01 19:22:25Z").unwrap(),
            "2026-12-01T19:22:25.0000000Z"
        );
        let a = normalize_history_date("2026-12-01 19:22:25.5Z").unwrap();
        let b = normalize_history_date("2026-12-01 19:22:25.4999999Z").unwrap();
        assert!(b < a);
    }

    #[test]
    fn history_pages_and_filters() {
        let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
        db.call_blocking(|conn| {
            insert_history(conn, &row(1, 7, "2026-11-01 10:00:00Z", 2, true))?;
            insert_history(conn, &row(2, 7, "2026-11-02 10:00:00.5Z", 1, false))?;
            insert_history(conn, &row(3, 8, "2026-11-03 10:00:00Z", 3, true))?;
            let (page, total) = history_page(conn, &HistoryFilter::default(), true, 0, 2)?;
            assert_eq!(
                (page.iter().map(|r| r.id).collect::<Vec<_>>(), total),
                (vec![3, 2], 3)
            );
            let filter = HistoryFilter {
                successful: Some(false),
                ..Default::default()
            };
            assert_eq!(history_page(conn, &filter, true, 0, 10)?.1, 1);
            let since = Utc.with_ymd_and_hms(2026, 11, 2, 0, 0, 0).unwrap();
            assert_eq!(history_since(conn, since, None)?.len(), 2);
            assert_eq!(history_of_indexer(conn, 7, Some(1), None)?.len(), 1);
            assert_eq!(history_of_indexer(conn, 7, None, Some(1))?[0].id, 2);
            Ok(())
        })
        .unwrap();
    }

    /// The History page's Clear: `ClearHistory`, Prowlarr's alone.
    #[test]
    fn clear_history_removes_every_row() {
        use crate::commands::CommandBody;
        let body = serde_json::json!({});
        assert_eq!(
            CommandBody::parse_for(Personality::Prowlarr, "ClearHistory", &body),
            Some(CommandBody::ClearHistory)
        );
        assert_eq!(
            CommandBody::parse_for(Personality::Sonarr, "ClearHistory", &body),
            None
        );
        let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
        db.call_blocking(|conn| {
            insert_history(conn, &row(1, 7, "2026-11-01 10:00:00Z", 2, true))?;
            insert_history(conn, &row(2, 8, "2026-11-02 10:00:00Z", 1, false))?;
            crate::prowlarr::housekeeping::clear_history(conn)?;
            assert_eq!(history_page(conn, &HistoryFilter::default(), true, 0, 10)?.1, 0);
            Ok(())
        })
        .unwrap();
    }
}
