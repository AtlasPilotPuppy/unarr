//! Reading an original application's SQLite database: what the importers
//! of every personality share.
//!
//! The legacy schema is read table by table through `SELECT *` and columns are
//! fetched by name, so a column added by a later migration is simply absent
//! (and defaulted) on older databases.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context;
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::types::{FromSql, Value as SqlValue};
use rusqlite::{Connection, OpenFlags, Row, Statement};
use serde::de::DeserializeOwned;
use serde_json::Value;
use unarr_core::indexers::rss::ReleaseInfo;
use unarr_core::model::*;
use unarr_core::store::provider_status::ProviderStatus;
use unarr_core::time;

/// What an import did.
#[derive(Debug, Default)]
pub struct ImportReport {
    pub migration_version: i64,
    /// Rows imported per legacy table.
    pub counts: BTreeMap<&'static str, usize>,
    /// Human-readable notes about anything skipped or defaulted.
    pub notes: Vec<String>,
    /// Legacy tables with rows the importer does not carry over, with
    /// their row counts.
    pub skipped: BTreeMap<String, i64>,
}

/// Tables with rows that nothing reads, by name: those not in `handled`.
pub(crate) fn skipped_tables(legacy: &Connection, handled: &[&str]) -> anyhow::Result<BTreeMap<String, i64>> {
    let mut stmt = legacy.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?;
    let names: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    let mut out = BTreeMap::new();
    for name in names {
        if handled.contains(&name.as_str()) {
            continue;
        }
        let rows: i64 = legacy.query_row(&format!("SELECT count(*) FROM \"{name}\""), [], |r| r.get(0))?;
        if rows > 0 {
            out.insert(name, rows);
        }
    }
    Ok(out)
}

/// A release as the originals store it (`ReleaseInfo` serialised by their
/// JSON settings: `downloadProtocol`, languages as objects), mapped to
/// Unarr's.
pub(crate) fn legacy_release(v: &Value) -> ReleaseInfo {
    let text = |k: &str| v[k].as_str().map(String::from);
    let int = |k: &str| v[k].as_i64().unwrap_or(0);
    ReleaseInfo {
        guid: text("guid").unwrap_or_default(),
        title: text("title").unwrap_or_default(),
        size: int("size"),
        download_url: text("downloadUrl"),
        info_url: text("infoUrl"),
        comment_url: text("commentUrl"),
        indexer_id: int("indexerId"),
        indexer: text("indexer").unwrap_or_default(),
        indexer_priority: v["indexerPriority"].as_i64().unwrap_or(25),
        season_search_maximum_single_episode_age: int("seasonSearchMaximumSingleEpisodeAge"),
        protocol: match v["downloadProtocol"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("usenet") => Protocol::Usenet,
            Some("torrent") => Protocol::Torrent,
            _ => protocol(int("downloadProtocol")),
        },
        tvdb_id: int("tvdbId"),
        tv_rage_id: int("tvRageId"),
        // Sonarr stores the id as text, Radarr its number.
        imdb_id: text("imdbId").or_else(|| {
            Some(int("imdbId"))
                .filter(|n| *n > 0)
                .map(|n| format!("tt{n:07}"))
        }),
        tmdb_id: int("tmdbId"),
        publish_date: text("publishDate")
            .and_then(|s| time::parse_utc(&s))
            .unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
        languages: v["languages"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|l| l["id"].as_i64().or_else(|| l.as_i64()))
                    .collect()
            })
            .unwrap_or_default(),
        indexer_flags: int("indexerFlags"),
        magnet_url: text("magnetUrl"),
        info_hash: text("infoHash"),
        seeders: v["seeders"].as_i64(),
        peers: v["peers"].as_i64(),
        container: text("container"),
        pending_release_reason: None,
    }
}

/// The status rows of a provider kind.
pub(crate) fn read_statuses(
    legacy: &Connection,
    table: &'static str,
) -> anyhow::Result<Vec<(i64, ProviderStatus)>> {
    read_table(legacy, table, |r| {
        Ok((
            r.req("ProviderId")?,
            ProviderStatus {
                initial_failure: r.timestamp("InitialFailure")?,
                most_recent_failure: r.timestamp("MostRecentFailure")?,
                escalation_level: r.or("EscalationLevel", 0)?,
                disabled_till: r.timestamp("DisabledTill")?,
                last_rss_sync_release_info: r
                    .json_opt("LastRssSyncReleaseInfo")?
                    .map(|v| serde_json::to_string(&legacy_release(&v)).unwrap_or_default()),
            },
        ))
    })
}

/// Open the legacy database read-only, and only read-only: the original's
/// data is never changed, as the README promises. (In a writable folder,
/// SQLite may leave a `-shm` and an empty `-wal` next to a WAL database.)
///
/// When the folder is writable, SQLite replays a leftover `-wal` itself,
/// creating the `-shm` it needs; a leftover rollback journal cannot be
/// applied without writing, so that import stops with a message.
///
/// When the folder is not writable (a read-only mount, say), SQLite cannot
/// create the `-shm` of a database in WAL mode, which the originals use, and
/// even a read-only open fails. The database is then opened `immutable`: the
/// originals are stopped before an import, so nothing changes it meanwhile.
/// An immutable open ignores a `-wal` or a journal, so a non-empty one left
/// behind stops the import instead of being silently skipped.
pub(crate) fn open_legacy(path: &Path) -> anyhow::Result<Connection> {
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    open_legacy_in(path, is_writable(folder))
}

/// Whether the current user may create files in `dir`: `access(2)` with
/// `W_OK`, which also fails on a read-only file system.
fn is_writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated string for the whole call.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// [`open_legacy`] with the writability of the folder given.
fn open_legacy_in(path: &Path, writable: bool) -> anyhow::Result<Connection> {
    let ro = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = if writable {
        Connection::open_with_flags(path, ro)
            .with_context(|| format!("opening {} read-only", path.display()))?
    } else {
        for (suffix, holds) in [
            ("-wal", "changes not yet in the database"),
            ("-journal", "a write that did not finish"),
        ] {
            let mut side = path.as_os_str().to_owned();
            side.push(suffix);
            let side = Path::new(&side);
            if std::fs::metadata(side).is_ok_and(|m| m.len() > 0) {
                anyhow::bail!(
                    "{} is left next to {} in a folder Unarr cannot write to: it holds {holds}, \
                     which a read-only folder does not let SQLite resolve. \
                     Start the original application and stop it cleanly (it then removes the file), \
                     or import a copy of the folder from a writable place",
                    side.display(),
                    path.display()
                );
            }
        }
        tracing::info!(path = %path.display(), "the folder is read-only: opening the database immutable");
        Connection::open_with_flags(immutable_uri(path)?, ro | OpenFlags::SQLITE_OPEN_URI)
            .with_context(|| format!("opening {} read-only (immutable)", path.display()))?
    };
    // Force a read so journal recovery problems surface here.
    conn.query_row("SELECT count(*) FROM VersionInfo", [], |r| r.get::<_, i64>(0))
        .with_context(|| {
            format!(
                "reading {} read-only; if the original application left a journal behind, \
                 stop it or copy its files (the database with any -wal and -shm) and import the copy",
                path.display()
            )
        })?;
    Ok(conn)
}

/// The URI under which another connection (an `ATTACH`) reads the legacy
/// database as [`open_legacy`] does: read-only, and immutable when its
/// folder cannot be written to. Call it after [`open_legacy`], which
/// refuses the leftover `-wal` or journal an immutable read would skip.
pub(crate) fn read_only_uri(path: &Path) -> anyhow::Result<String> {
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    read_only_uri_in(path, is_writable(folder))
}

/// [`read_only_uri`] with the writability of the folder given.
fn read_only_uri_in(path: &Path, writable: bool) -> anyhow::Result<String> {
    if writable {
        Ok(file_uri(path)? + "?mode=ro")
    } else {
        Ok(file_uri(path)? + "?mode=ro&immutable=1")
    }
}

/// `file://<absolute path>?immutable=1`.
fn immutable_uri(path: &Path) -> anyhow::Result<String> {
    Ok(file_uri(path)? + "?immutable=1")
}

/// `file://<absolute path>`, with the characters a URI path cannot hold as
/// such percent-encoded. The authority is spelled out (empty) so that a
/// path starting with `//` is not read as one.
fn file_uri(path: &Path) -> anyhow::Result<String> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::path::absolute(path).with_context(|| format!("resolving {}", path.display()))?;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(uri)
}

/// Row with column lookup by name that tolerates absent columns.
pub(crate) struct LegacyRow<'a> {
    row: &'a Row<'a>,
    names: &'a [String],
    table: &'static str,
}

impl LegacyRow<'_> {
    fn index(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n == name)
    }

    /// Required column.
    pub(crate) fn req<T: FromSql>(&self, name: &str) -> anyhow::Result<T> {
        let i = self
            .index(name)
            .ok_or_else(|| anyhow::anyhow!("{}.{name} is missing in this database", self.table))?;
        self.row
            .get::<_, T>(i)
            .with_context(|| format!("{}.{name}", self.table))
    }

    /// Column that may be NULL or absent.
    pub(crate) fn opt<T: FromSql>(&self, name: &str) -> anyhow::Result<Option<T>> {
        match self.index(name) {
            None => Ok(None),
            Some(i) => self
                .row
                .get::<_, Option<T>>(i)
                .with_context(|| format!("{}.{name}", self.table)),
        }
    }

    /// Column with a default when NULL or absent.
    pub(crate) fn or<T: FromSql>(&self, name: &str, default: T) -> anyhow::Result<T> {
        Ok(self.opt(name)?.unwrap_or(default))
    }

    pub(crate) fn text(&self, name: &str) -> anyhow::Result<Option<String>> {
        // Sonarr stores the empty string for "no value" in several text
        // columns; the API omits those, so they become None here.
        Ok(self.opt::<String>(name)?.filter(|s| !s.is_empty()))
    }

    pub(crate) fn flag(&self, name: &str, default: bool) -> anyhow::Result<bool> {
        Ok(self.or::<i64>(name, default as i64)? != 0)
    }

    pub(crate) fn json<T: DeserializeOwned + Default>(&self, name: &str) -> anyhow::Result<T> {
        match self.opt::<String>(name)? {
            Some(s) if !s.trim().is_empty() => {
                serde_json::from_str(&s).with_context(|| format!("{}.{name} JSON", self.table))
            }
            _ => Ok(T::default()),
        }
    }

    pub(crate) fn json_opt(&self, name: &str) -> anyhow::Result<Option<Value>> {
        match self.opt::<String>(name)? {
            Some(s) if !s.trim().is_empty() => Ok(Some(
                serde_json::from_str(&s).with_context(|| format!("{}.{name} JSON", self.table))?,
            )),
            _ => Ok(None),
        }
    }

    pub(crate) fn timestamp(&self, name: &str) -> anyhow::Result<Option<DateTime<Utc>>> {
        match self.opt::<SqlValue>(name)? {
            None | Some(SqlValue::Null) => Ok(None),
            Some(SqlValue::Text(s)) => time::parse_utc(&s)
                .map(Some)
                .ok_or_else(|| anyhow::anyhow!("{}.{name}: bad timestamp {s:?}", self.table)),
            Some(other) => anyhow::bail!("{}.{name}: unexpected {other:?}", self.table),
        }
    }

    pub(crate) fn timestamp_req(&self, name: &str) -> anyhow::Result<DateTime<Utc>> {
        self.timestamp(name)?
            .ok_or_else(|| anyhow::anyhow!("{}.{name} is NULL", self.table))
    }

    pub(crate) fn date(&self, name: &str) -> anyhow::Result<Option<NaiveDate>> {
        match self.text(name)? {
            None => Ok(None),
            Some(s) => time::parse_date(&s)
                .map(Some)
                .ok_or_else(|| anyhow::anyhow!("{}.{name}: bad date {s:?}", self.table)),
        }
    }
}

/// Run `SELECT * FROM table` and map every row.
pub(crate) fn read_table<T>(
    legacy: &Connection,
    table: &'static str,
    mut map: impl FnMut(&LegacyRow) -> anyhow::Result<T>,
) -> anyhow::Result<Vec<T>> {
    let exists: i64 = legacy.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |r| r.get(0),
    )?;
    if exists == 0 {
        tracing::warn!(table, "legacy table missing, skipping");
        return Ok(Vec::new());
    }
    let mut stmt: Statement = legacy.prepare(&format!("SELECT * FROM \"{table}\" ORDER BY Id"))?;
    let names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(map(&LegacyRow {
            row,
            names: &names,
            table,
        })?);
    }
    Ok(out)
}

/// `{"quality": 7, "revision": {"version": 1, "real": 0, "isRepack": false}}`
pub(crate) fn quality_model(v: Option<Value>) -> QualityModel {
    let Some(v) = v else {
        return QualityModel::default();
    };
    QualityModel {
        quality_id: v["quality"].as_i64().unwrap_or(0),
        version: v["revision"]["version"].as_i64().unwrap_or(1),
        real: v["revision"]["real"].as_i64().unwrap_or(0),
        is_repack: v["revision"]["isRepack"].as_bool().unwrap_or(false),
    }
}

pub(crate) fn protocol(v: i64) -> Protocol {
    match v {
        1 => Protocol::Usenet,
        2 => Protocol::Torrent,
        _ => Protocol::Unknown,
    }
}

pub(crate) fn history_event(v: i64) -> HistoryEvent {
    HistoryEvent::from_number(v).unwrap_or(HistoryEvent::Unknown)
}

/// A provider row (indexer, download client, notification, import list,
/// metadata consumer): the columns every kind has, with the flags of its
/// kind as `attributes`.
pub(crate) fn provider_row(r: &LegacyRow, kind: ProviderKind, attributes: Value) -> anyhow::Result<Provider> {
    Ok(Provider {
        kind,
        id: r.req("Id")?,
        name: r.req("Name")?,
        implementation: r.req("Implementation")?,
        config_contract: r.or("ConfigContract", String::new())?,
        settings: r.json_opt("Settings")?.unwrap_or(serde_json::json!({})),
        tags: r.json("Tags")?,
        attributes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use unarr_core::Db;
    use unarr_core::Personality;

    type Import = fn(&Path, &Db) -> anyhow::Result<ImportReport>;

    const FIXTURES: [(&str, Personality, Import); 4] = [
        ("sonarr/sonarr.db", Personality::Sonarr, crate::sonarr::import),
        ("radarr/radarr.db", Personality::Radarr, crate::radarr::import),
        (
            "prowlarr/prowlarr.db",
            Personality::Prowlarr,
            crate::prowlarr::import,
        ),
        ("lidarr/lidarr.db", Personality::Lidarr, crate::lidarr::import),
    ];

    fn fixture(rel: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(rel)
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("unarr-ro-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A copy of a fixture in WAL mode, as the originals keep their
    /// databases, cleanly closed: no `-wal` or `-shm` next to it.
    fn wal_copy(rel: &str, dir: &Path) -> PathBuf {
        let copy = dir.join(Path::new(rel).file_name().unwrap());
        std::fs::copy(fixture(rel), &copy).unwrap();
        let conn = Connection::open(&copy).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        drop(conn);
        assert_eq!(
            std::fs::read(&copy).unwrap()[18..20],
            [2, 2],
            "WAL mode in the header"
        );
        copy
    }

    fn side(path: &Path, suffix: &str) -> PathBuf {
        let mut s = path.as_os_str().to_owned();
        s.push(suffix);
        PathBuf::from(s)
    }

    /// The path every importer opens through: a WAL database in a folder
    /// that cannot be written to is read immutable, and nothing is created
    /// next to it.
    #[test]
    fn a_wal_database_in_a_read_only_folder_is_read_immutable() {
        for (rel, _, _) in FIXTURES {
            let dir = temp_dir("immutable");
            let copy = wal_copy(rel, &dir);
            let conn = open_legacy_in(&copy, false).unwrap();
            let n: i64 = conn
                .query_row("SELECT count(*) FROM VersionInfo", [], |r| r.get(0))
                .unwrap();
            assert!(n > 0, "{rel}");
            drop(conn);
            assert!(!side(&copy, "-shm").exists(), "{rel}: -shm created");
            assert!(!side(&copy, "-wal").exists(), "{rel}: -wal created");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The characters a URI would read otherwise are percent-encoded.
    #[test]
    fn the_immutable_uri_encodes_the_path() {
        let uri = immutable_uri(Path::new("/data/a b?#%/sonarr.db")).unwrap();
        assert_eq!(uri, "file:///data/a%20b%3F%23%25/sonarr.db?immutable=1");
        // A path given with two leading slashes is not read as an authority.
        let uri = immutable_uri(Path::new("//data/sonarr.db")).unwrap();
        assert_eq!(uri, "file:////data/sonarr.db?immutable=1");
        let dir = temp_dir("a b?#%");
        let copy = wal_copy("sonarr/sonarr.db", &dir);
        open_legacy_in(&copy, false).unwrap();
        let mut doubled = std::ffi::OsString::from("/");
        doubled.push(&copy);
        open_legacy_in(Path::new(&doubled), false).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The URI of an `ATTACH` (Lidarr's music tables) reads a WAL database
    /// in a read-only folder immutable too, and creates nothing next to it.
    #[test]
    fn an_attached_wal_database_in_a_read_only_folder_is_read_immutable() {
        let dir = temp_dir("attach a?#%");
        let copy = wal_copy("lidarr/lidarr.db", &dir);
        let uri = read_only_uri_in(&copy, false).unwrap();
        assert!(
            uri.starts_with("file:///") && uri.ends_with("?mode=ro&immutable=1"),
            "{uri}"
        );
        let conn = Connection::open_in_memory().unwrap();
        conn.execute("ATTACH DATABASE ?1 AS legacy", [&uri]).unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM legacy.Artists", [], |r| r.get(0))
            .unwrap();
        assert!(n > 0);
        drop(conn);
        assert!(!side(&copy, "-shm").exists(), "-shm created");
        assert!(!side(&copy, "-wal").exists(), "-wal created");
        assert!(read_only_uri_in(&copy, true).unwrap().ends_with("?mode=ro"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `-wal` left behind holds pages an immutable open would not read:
    /// the import stops and says what to do.
    #[test]
    fn a_leftover_wal_in_a_read_only_folder_is_refused() {
        let dir = temp_dir("leftover");
        let live = dir.join("live");
        std::fs::create_dir_all(&live).unwrap();
        let db = wal_copy("sonarr/sonarr.db", &live);
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA wal_autocheckpoint = 0; DELETE FROM Series;")
            .unwrap();
        // The files as a crashed or still running original leaves them.
        let left = dir.join("left");
        std::fs::create_dir_all(&left).unwrap();
        for suffix in ["", "-wal"] {
            std::fs::copy(side(&db, suffix), side(&left.join("sonarr.db"), suffix)).unwrap();
        }
        drop(conn);
        let err = open_legacy_in(&left.join("sonarr.db"), false).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("sonarr.db-wal"), "{msg}");
        assert!(msg.contains("stop it cleanly"), "{msg}");
        // A writable folder lets SQLite replay it: the deletion is seen.
        let conn = open_legacy_in(&left.join("sonarr.db"), true).unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM Series", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole import, and Prowlarr's definitions, from a folder whose
    /// permissions forbid writing. Root writes anyway, so there the folder
    /// stays writable and only the importers' normal path runs.
    #[test]
    fn imports_from_a_read_only_folder() {
        for (rel, personality, import) in FIXTURES {
            let dir = temp_dir("folder");
            let copy = wal_copy(rel, &dir);
            let prowlarr = rel.starts_with("prowlarr");
            if prowlarr {
                std::fs::create_dir_all(dir.join("Definitions")).unwrap();
                std::fs::write(dir.join("Definitions/a.yml"), "id: a\n").unwrap();
            }
            set_mode(&dir, 0o555);
            let report = import(&copy, &Db::open_in_memory_for(personality).unwrap());
            let target = temp_dir("target");
            let copied = prowlarr.then(|| crate::prowlarr::copy_definitions(&dir, &target));
            set_mode(&dir, 0o755);
            assert!(report.unwrap().migration_version > 0, "{rel}");
            if let Some(copied) = copied {
                assert_eq!(copied.unwrap(), 1);
                assert!(target.join("Definitions/a.yml").is_file());
            }
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::remove_dir_all(&target);
        }
    }

    fn set_mode(dir: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}
