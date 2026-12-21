//! SQLite access. One connection per database, owned by a dedicated thread;
//! callers hand it closures and await the result.
//!
//! The originals keep thousands of rows and a single user, so one serialised
//! connection is plenty and keeps every query off the async runtime.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, Weak};
use std::thread;

use rusqlite::Connection;

use crate::Personality;

/// Sonarr's schema migrations, applied in order. `PRAGMA user_version`
/// records how many have run. The tables every personality has are written
/// once, under `migrations/shared`, and applied with the series side; the
/// sequence is the one `unarr-sonarr.db` files have gone through since
/// phase 1 and must stay so.
const SONARR_MIGRATIONS: &[&str] = &[
    concat!(
        include_str!("../migrations/shared/0001_core.sql"),
        include_str!("../migrations/sonarr/0001_series.sql")
    ),
    include_str!("../migrations/shared/0002_provider_status.sql"),
    include_str!("../migrations/sonarr/0003_download_history.sql"),
    concat!(
        include_str!("../migrations/shared/0004_commands.sql"),
        include_str!("../migrations/sonarr/0004_pending_releases.sql")
    ),
    include_str!("../migrations/sonarr/0005_history_download_id.sql"),
    include_str!("../migrations/shared/0006_sequences.sql"),
    concat!(
        include_str!("../migrations/sonarr/0007_import_list_items.sql"),
        include_str!("../migrations/shared/0007_import_list_status.sql")
    ),
    include_str!("../migrations/sonarr/0008_episode_statistics.sql"),
    include_str!("../migrations/sonarr/0009_extra_files.sql"),
    include_str!("../migrations/shared/0010_update_history.sql"),
    include_str!("../migrations/sonarr/0011_decision_lookups.sql"),
];

/// Radarr's: the shared tables as they stood when the movie side was
/// written, with the movie side; then the shared tables added since, in
/// the order `unarr-radarr.db` files go through them.
const RADARR_MIGRATIONS: &[&str] = &[
    concat!(
        include_str!("../migrations/shared/0001_core.sql"),
        include_str!("../migrations/shared/0002_provider_status.sql"),
        include_str!("../migrations/shared/0004_commands.sql"),
        include_str!("../migrations/shared/0006_sequences.sql"),
        include_str!("../migrations/shared/0007_import_list_status.sql"),
        include_str!("../migrations/radarr/0001_movies.sql")
    ),
    include_str!("../migrations/shared/0010_update_history.sql"),
    RADARR_MEDIA_INFO_STREAMS,
];

/// Prowlarr's: the shared tables a personality without media needs, and
/// its own, then what its side added since.
const PROWLARR_MIGRATIONS: &[&str] = &[
    concat!(
        include_str!("../migrations/shared/0001_core.sql"),
        include_str!("../migrations/shared/0002_provider_status.sql"),
        include_str!("../migrations/shared/0004_commands.sql"),
        include_str!("../migrations/shared/0006_sequences.sql"),
        include_str!("../migrations/shared/0007_import_list_status.sql"),
        include_str!("../migrations/shared/0010_update_history.sql"),
        include_str!("../migrations/prowlarr/0001_prowlarr.sql")
    ),
    include_str!("../migrations/prowlarr/0002_solver_user_agents.sql"),
];

/// Lidarr's: the shared tables and the music side, then what the music
/// side added since.
const LIDARR_MIGRATIONS: &[&str] = &[
    concat!(
        include_str!("../migrations/shared/0001_core.sql"),
        include_str!("../migrations/shared/0002_provider_status.sql"),
        include_str!("../migrations/shared/0004_commands.sql"),
        include_str!("../migrations/shared/0006_sequences.sql"),
        include_str!("../migrations/shared/0007_import_list_status.sql"),
        include_str!("../migrations/shared/0010_update_history.sql"),
        include_str!("../migrations/lidarr/0001_music.sql")
    ),
    include_str!("../migrations/lidarr/0002_tracks_recording.sql"),
];

/// Radarr's migration 243 for the media info of the movie files, also run
/// by the importer on a database older than 243.
pub const RADARR_MEDIA_INFO_STREAMS: &str = include_str!("../migrations/radarr/0002_media_info_streams.sql");

/// The migration set of a personality's database.
fn migrations(personality: Personality) -> &'static [&'static str] {
    match personality {
        Personality::Sonarr => SONARR_MIGRATIONS,
        Personality::Lidarr => LIDARR_MIGRATIONS,
        Personality::Radarr => RADARR_MIGRATIONS,
        Personality::Prowlarr => PROWLARR_MIGRATIONS,
    }
}

type Job = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

/// How long a write waits for the lock another connection holds: the
/// housekeeping's `VACUUM` (`Db::vacuum_aside`), which lasts some seconds
/// on a NAS.
const VACUUM_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Handle to a database thread. Cheap to clone; the thread exits when the
/// last handle is dropped.
#[derive(Clone)]
pub struct Db {
    tx: mpsc::Sender<Job>,
    /// The caches told which rows the thread's calls write.
    watchers: Watchers,
    /// The file, for the work done on a connection of its own (`VACUUM`
    /// off the thread); none for an in-memory database.
    path: Option<std::sync::Arc<std::path::PathBuf>>,
    /// The thread, shared by every handle, for `close`.
    thread: Arc<thread::JoinHandle<()>>,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Db")
    }
}

impl Db {
    /// Open (creating if needed) the database of `personality` at `path`,
    /// enable WAL and foreign keys, and bring the schema up to date.
    pub fn open(path: &Path, personality: Personality) -> anyhow::Result<Db> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // As long as the housekeeping's `VACUUM` may last (`vacuum_aside`):
        // a write that comes meanwhile waits for it instead of failing.
        conn.busy_timeout(VACUUM_WAIT)?;
        let mut db = Self::start(conn, personality)?;
        db.path = Some(std::sync::Arc::new(path.to_path_buf()));
        Ok(db)
    }

    /// `VACUUM` on a connection of its own, off the database thread, for
    /// the housekeeping. In WAL mode the thread's reads go on meanwhile
    /// (they read the last commit). A write holds the thread until the
    /// `VACUUM` ends (up to `VACUUM_WAIT`, the busy timeout of both
    /// connections), and the calls queued behind it wait with it, as they
    /// would all have waited behind a `VACUUM` run on the thread. The
    /// thread's transactions are immediate (`start`), so a write never
    /// fails for having read before the `VACUUM` committed. Measured on a
    /// Lidarr library of 255,920 tracks (190 MB): 0.6 to 0.9 s on the
    /// cloud session's machine; on a NAS some seconds. An in-memory
    /// database has no second connection: it is compacted on the thread.
    pub fn vacuum_aside(&self) -> anyhow::Result<()> {
        let Some(path) = &self.path else {
            return self.call_blocking(|conn| Ok(conn.execute_batch("VACUUM")?));
        };
        let conn = Connection::open(path.as_ref())?;
        // A write of the thread's that holds the lock is waited for.
        conn.busy_timeout(VACUUM_WAIT)?;
        conn.execute_batch("VACUUM")?;
        Ok(())
    }

    /// A private in-memory database with Sonarr's schema applied. For tests
    /// and for importing without touching disk.
    pub fn open_in_memory() -> anyhow::Result<Db> {
        Self::open_in_memory_for(Personality::Sonarr)
    }

    /// A private in-memory database with the schema of `personality`.
    pub fn open_in_memory_for(personality: Personality) -> anyhow::Result<Db> {
        Self::start(Connection::open_in_memory()?, personality)
    }

    fn start(mut conn: Connection, personality: Personality) -> anyhow::Result<Db> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // The lock is taken at `BEGIN`, where the busy timeout waits for
        // it. A deferred transaction that read before another connection's
        // commit (`vacuum_aside`) would fail at its first write, without
        // waiting. The thread is the only writer otherwise: nothing is lost.
        conn.set_transaction_behavior(rusqlite::TransactionBehavior::Immediate);
        refuse_another_personality(&conn, personality)?;
        migrate(&mut conn, personality)?;
        let watchers = Watchers::default();
        let hooked = watchers.install(&mut conn);
        let (tx, rx) = mpsc::channel::<Job>();
        let watching = watchers.clone();
        // The thread logs where its opener does: one process serves several
        // personalities, each with a `tracing` dispatcher of its own.
        let log = tracing::dispatcher::get_default(|d| d.clone());
        let thread = thread::Builder::new().name("unarr-db".into()).spawn(move || {
            let _log = tracing::dispatcher::set_default(&log);
            for job in rx {
                // A call that panics is caught where it runs (`answer`),
                // which tells its caller. The catch here is not for the
                // call but for what a job does around it: the line
                // `answer` logs, the release of a result no caller waits
                // for any more. None of these is known to panic, and one
                // that did would otherwise end this thread: it owns the
                // only connection, and without it the personality has no
                // database until the process starts again.
                let served = crate::panics::catch_sync(|| job(&mut conn));
                let closed = crate::panics::catch_sync(|| roll_back_what_was_left_open(&conn));
                watching.account(&conn, &hooked);
                for panic in [served, closed].into_iter().filter_map(Result::err) {
                    // Not through `tracing`: a log layer that panicked is
                    // one of the ways here.
                    eprintln!("unarr-db: {panic}, outside a database call; the thread goes on");
                }
            }
        })?;
        Ok(Db {
            tx,
            watchers,
            path: None,
            thread: Arc::new(thread),
        })
    }

    /// Drop this handle; when it is the last, wait until the thread has
    /// closed the connection. Dropping a `Db` does not wait: SQLite may
    /// still checkpoint the WAL and delete `-wal` and `-shm` by name
    /// afterwards, so a caller that then moves or reopens the files closes
    /// it with this first.
    pub fn close(self) {
        let Db { tx, thread, .. } = self;
        drop(tx);
        // Only the last handle gets the thread; it ends once every sender
        // is gone. A panic there was already logged by the thread.
        if let Some(thread) = Arc::into_inner(thread) {
            let _ = thread.join();
        }
    }

    /// A watcher of the rows written in `tables` from now on, for a cache
    /// of what is built from them. It starts with everything changed.
    pub fn watch(&self, tables: &'static [&'static str]) -> Arc<Watcher> {
        self.watchers.add(tables)
    }

    /// Run `f` on the database thread and await its result.
    pub async fn call<T, F>(&self, f: F) -> anyhow::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> anyhow::Result<T> + Send + 'static,
    {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(Box::new(move |conn| {
                let _ = reply_tx.send(answer(f, conn));
            }))
            .map_err(|_| anyhow::anyhow!("database thread is gone"))?;
        reply_rx
            .await
            .map_err(|_| anyhow::anyhow!("database thread dropped the request"))?
    }

    /// Run `f` on the database thread and block the caller until it is done.
    /// For synchronous contexts such as the importer and tests.
    pub fn call_blocking<T, F>(&self, f: F) -> anyhow::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> anyhow::Result<T> + Send + 'static,
    {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(Box::new(move |conn| {
                let _ = reply_tx.send(answer(f, conn));
            }))
            .map_err(|_| anyhow::anyhow!("database thread is gone"))?;
        reply_rx
            .recv()
            .map_err(|_| anyhow::anyhow!("database thread dropped the request"))?
    }
}

/// A `Transaction` rolls back as it is dropped, unwinding included. One
/// begun by hand would still be open after its call, and every later call
/// would join it.
fn roll_back_what_was_left_open(conn: &Connection) {
    if !conn.is_autocommit() {
        tracing::error!("A database call left a transaction open: rolled back");
        if let Err(e) = conn.execute_batch("ROLLBACK") {
            tracing::error!(error = %e, "The open transaction could not be rolled back");
        }
    }
}

/// What a call answers: its result, or the panic it ended with as an
/// error, so that the caller gets an answer either way.
fn answer<T>(
    f: impl FnOnce(&mut Connection) -> anyhow::Result<T>,
    conn: &mut Connection,
) -> anyhow::Result<T> {
    crate::panics::catch_sync(|| f(conn)).unwrap_or_else(|panic| {
        tracing::error!("A database call {panic}");
        Err(anyhow::Error::new(panic))
    })
}

/// The rows written since a cache last looked, as SQLite's update hook
/// tells them: the table and the rowid of each row inserted, updated or
/// deleted, a rolled-back write included (a cache then rebuilds for
/// nothing). A change the hook does not see (a table emptied by the
/// truncate optimisation, a table without rowid) counts as everything
/// changed: after each call the connection's count of changed rows is
/// checked against the rows the hook told.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Anything may have changed: the cache starts again.
    pub all: bool,
    /// The rowids written, by table, among the watched tables.
    pub rows: HashMap<&'static str, HashSet<i64>>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        !self.all && self.rows.is_empty()
    }

    /// The rowids written in `table`.
    pub fn of(&self, table: &str) -> impl Iterator<Item = i64> + '_ {
        self.rows.get(table).into_iter().flatten().copied()
    }

    pub fn touches(&self, table: &str) -> bool {
        self.all || self.rows.contains_key(table)
    }
}

/// More rows than a cache would rebuild one by one: past this, everything.
const WATCHED_ROWS: usize = 10_000;

/// One cache's view of the writes: see [`Db::watch`].
#[derive(Debug)]
pub struct Watcher {
    tables: &'static [&'static str],
    changes: Mutex<Changes>,
}

impl Watcher {
    /// The changes since the last take, and none from now on. Taken in a
    /// call on the database thread, it holds every write of the calls
    /// before it, and the call reads the rows as those writes left them.
    pub fn take(&self) -> Changes {
        std::mem::take(&mut *self.changes.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn note(&self, table: &str, rowid: i64) {
        let Some(table) = self.tables.iter().find(|t| **t == table) else {
            return;
        };
        let mut changes = self.changes.lock().unwrap_or_else(|e| e.into_inner());
        if changes.all {
            return;
        }
        let rows = changes.rows.entry(table).or_default();
        rows.insert(rowid);
        if rows.len() > WATCHED_ROWS {
            changes.rows.clear();
            changes.all = true;
        }
    }

    fn everything(&self) {
        let mut changes = self.changes.lock().unwrap_or_else(|e| e.into_inner());
        changes.rows.clear();
        changes.all = true;
    }
}

/// The watchers of one database, kept as long as their caches are.
#[derive(Clone, Default)]
struct Watchers(Arc<Mutex<Vec<Weak<Watcher>>>>);

impl Watchers {
    fn add(&self, tables: &'static [&'static str]) -> Arc<Watcher> {
        let watcher = Arc::new(Watcher {
            tables,
            changes: Mutex::new(Changes {
                all: true,
                rows: HashMap::new(),
            }),
        });
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|w| w.strong_count() > 0);
        all.push(Arc::downgrade(&watcher));
        watcher
    }

    fn each(&self, f: impl Fn(&Watcher)) {
        let all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        for watcher in all.iter().filter_map(Weak::upgrade) {
            f(&watcher);
        }
    }

    /// The update hook on the thread's connection; what it answers counts
    /// the rows it was told of, for [`Watchers::account`].
    fn install(&self, conn: &mut Connection) -> Hooked {
        let hooked = Hooked {
            rows: Arc::new(AtomicU64::new(0)),
            total: std::cell::Cell::new(conn.total_changes()),
        };
        let (watchers, rows) = (self.clone(), hooked.rows.clone());
        conn.update_hook(Some(
            move |_: rusqlite::hooks::Action, db: &str, table: &str, rowid: i64| {
                rows.fetch_add(1, Ordering::Relaxed);
                if db == "main" {
                    watchers.each(|w| w.note(table, rowid));
                }
            },
        ))
        .expect("the update hook of a connection of our own");
        hooked
    }

    /// After a call: rows changed that the hook was not told of mean
    /// everything changed.
    fn account(&self, conn: &Connection, hooked: &Hooked) {
        let total = conn.total_changes();
        let changed = total.saturating_sub(hooked.total.replace(total));
        let told = hooked.rows.swap(0, Ordering::Relaxed);
        if changed > told {
            self.each(Watcher::everything);
        }
    }
}

/// What the update hook counted, against the connection's own count.
struct Hooked {
    rows: Arc<AtomicU64>,
    total: std::cell::Cell<u64>,
}

/// Before the migration sets were split, `--personalities radarr` gave
/// `unarr-radarr.db` Sonarr's tables. Such a file holds nothing (nothing
/// was imported into it and it served a clone of Sonarr) and its
/// `user_version` counts another sequence, so it is refused with what to do
/// rather than migrated or silently replaced. `unarr-lidarr.db` likewise,
/// before milestone 6a gave Lidarr tables of its own.
fn refuse_another_personality(conn: &Connection, personality: Personality) -> anyhow::Result<()> {
    let has = |table: &str| -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [table],
            |r| r.get(0),
        )
    };
    let foreign = match personality {
        Personality::Radarr => has("series")?,
        Personality::Sonarr => has("movies")?,
        Personality::Lidarr => has("series")? || has("movies")?,
        Personality::Prowlarr => has("series")? || has("movies")?,
    };
    anyhow::ensure!(
        !foreign,
        "{} holds another application's tables (a build older than the {} personality gave \
         {} Sonarr's schema and no data): move the file away and start again, with \
         --import-from to import the original installation",
        personality.db_file(),
        personality.app_name(),
        personality.db_file()
    );
    Ok(())
}

/// Apply the migrations of `personality` not yet recorded in `user_version`.
pub fn migrate(conn: &mut Connection, personality: Personality) -> anyhow::Result<()> {
    let migrations = migrations(personality);
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let current = usize::try_from(current).unwrap_or(usize::MAX);
    anyhow::ensure!(
        current <= migrations.len(),
        "database schema version {current} is newer than this build ({})",
        migrations.len()
    );
    for (i, sql) in migrations.iter().enumerate().skip(current) {
        let version = i + 1;
        tracing::info!(version, "applying schema migration");
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", version as i64)?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(changes: &Changes, table: &str) -> Vec<i64> {
        let mut rows: Vec<i64> = changes.of(table).collect();
        rows.sort_unstable();
        rows
    }

    #[test]
    fn a_watcher_is_told_the_rows_its_tables_are_written() {
        let db = Db::open_in_memory_for(Personality::Radarr).unwrap();
        let watcher = db.watch(&["tags", "config"]);
        assert!(watcher.take().all, "a new watcher starts with everything changed");
        assert!(watcher.take().is_empty(), "and nothing once taken");
        db.call_blocking(|c| {
            c.execute_batch(
                "INSERT INTO tags (id, label) VALUES (3, 'a'), (5, 'b');
                 UPDATE tags SET label = 'c' WHERE id = 5;
                 INSERT INTO root_folders (id, path) VALUES (1, '/movies');",
            )?;
            Ok(())
        })
        .unwrap();
        let changes = watcher.take();
        assert!(!changes.all);
        assert_eq!(rows(&changes, "tags"), [3, 5]);
        assert!(
            !changes.touches("root_folders"),
            "a table not watched is not told"
        );
        // A write rolled back is told all the same: a cache rebuilds for
        // nothing, never misses one.
        db.call_blocking(|c| {
            let tx = c.transaction()?;
            tx.execute("DELETE FROM tags WHERE id = 3", [])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(rows(&watcher.take(), "tags"), [3]);
        // A key that is not the rowid: the row's rowid all the same.
        db.call_blocking(|c| Ok(c.execute("INSERT INTO config (key, value) VALUES ('k', 'v')", [])?))
            .unwrap();
        assert_eq!(rows(&watcher.take(), "config").len(), 1);
    }

    #[test]
    fn a_change_the_hook_is_not_told_is_everything() {
        let db = Db::open_in_memory_for(Personality::Radarr).unwrap();
        let watcher = db.watch(&["tags"]);
        watcher.take();
        db.call_blocking(|c| {
            c.execute_batch("INSERT INTO tags (id, label) VALUES (1, 'a'), (2, 'b'); INSERT INTO root_folders (id, path) VALUES (1, '/m');")?;
            Ok(())
        })
        .unwrap();
        watcher.take();
        // The truncate optimisation empties a table without telling the
        // hook, whatever the table: the count of changed rows does. The
        // thread counts after it answers a call, so the watcher is taken in
        // the next call, as `Watcher::take` says.
        let take = |w: &Arc<Watcher>| {
            let w = w.clone();
            db.call_blocking(move |_| Ok(w.take())).unwrap()
        };
        db.call_blocking(|c| Ok(c.execute("DELETE FROM root_folders", [])?))
            .unwrap();
        assert!(take(&watcher).all);
        db.call_blocking(|c| Ok(c.execute("DELETE FROM tags", [])?))
            .unwrap();
        assert!(take(&watcher).all);
    }

    #[test]
    fn rows_a_cascade_deletes_are_told() {
        let db = Db::open_in_memory_for(Personality::Radarr).unwrap();
        let watcher = db.watch(&["child"]);
        db.call_blocking(|c| {
            c.execute_batch(
                "CREATE TABLE parent (id INTEGER PRIMARY KEY);
                 CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent(id) ON DELETE CASCADE);
                 INSERT INTO parent (id) VALUES (1);
                 INSERT INTO child (id, parent_id) VALUES (4, 1), (6, 1);",
            )?;
            Ok(())
        })
        .unwrap();
        watcher.take();
        db.call_blocking(|c| Ok(c.execute("DELETE FROM parent WHERE id = 1", [])?))
            .unwrap();
        let changes = watcher.take();
        assert!(!changes.all, "{changes:?}");
        assert_eq!(rows(&changes, "child"), [4, 6]);
    }

    #[test]
    fn a_watcher_past_its_rows_is_told_everything() {
        let db = Db::open_in_memory_for(Personality::Radarr).unwrap();
        let watcher = db.watch(&["tags"]);
        watcher.take();
        db.call_blocking(|c| {
            let tx = c.transaction()?;
            for id in 0..=WATCHED_ROWS as i64 {
                tx.execute("INSERT INTO tags (id, label) VALUES (?1, ?1)", [id])?;
            }
            tx.commit()?;
            Ok(())
        })
        .unwrap();
        let changes = watcher.take();
        assert!(changes.all && changes.rows.is_empty());
    }

    #[test]
    fn migrations_apply_once_and_are_idempotent() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, Personality::Sonarr).unwrap();
        migrate(&mut conn, Personality::Sonarr).unwrap();
        let v: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        // The sequence existing unarr-sonarr.db files went through.
        assert_eq!(v, 11);
        // What every decided release looks up is indexed (issue #143).
        for index in ["scene_mappings_parse_term", "blocklist_series"] {
            let found: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                    [index],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(found, 1, "{index}");
        }
        let tables: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'series'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 1);
    }

    #[test]
    fn a_call_that_panics_is_an_error_and_the_thread_goes_on() {
        crate::panics::install_hook();
        let db = Db::open_in_memory().unwrap();
        let tags = |db: &Db| -> i64 {
            db.call_blocking(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))?))
                .unwrap()
        };
        let before = tags(&db);

        // Inside a transaction, after a write: the caller is told, and the
        // write is not there.
        let failed = db.call_blocking(|conn| -> anyhow::Result<()> {
            let tx = conn.transaction()?;
            tx.execute("INSERT INTO tags (label) VALUES ('half')", [])?;
            let rows: Vec<i64> = Vec::new();
            let _ = rows[3];
            tx.commit()?;
            Ok(())
        });
        let error = failed.unwrap_err();
        let panic = error.downcast_ref::<crate::panics::Panicked>().unwrap();
        assert!(panic.message.contains("index out of bounds"), "{panic}");
        assert!(panic.location.as_deref().unwrap().contains("db.rs:"), "{panic}");
        assert_eq!(tags(&db), before);

        // A transaction begun by hand and left open is rolled back too.
        let failed = db.call_blocking(|conn| -> anyhow::Result<()> {
            conn.execute_batch("BEGIN; INSERT INTO tags (label) VALUES ('open')")?;
            panic!("with a transaction open");
        });
        assert!(failed.is_err());
        assert_eq!(tags(&db), before);

        // The same from an async caller, and the thread still writes.
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let failed: anyhow::Result<()> = runtime.block_on(db.call(|_| panic!("asked from a task")));
        assert!(failed.unwrap_err().to_string().ends_with("asked from a task"));
        db.call_blocking(|conn| Ok(conn.execute("INSERT INTO tags (label) VALUES ('kept')", [])?))
            .unwrap();
        assert_eq!(tags(&db), before + 1);
    }

    /// A panic in a job outside its call does not end the thread: here
    /// the release of a result whose caller stopped waiting.
    #[test]
    fn a_panic_around_a_call_leaves_the_thread_serving() {
        struct Unsent;
        impl Drop for Unsent {
            fn drop(&mut self) {
                panic!("released without a caller");
            }
        }

        crate::panics::install_hook();
        let db = Db::open_in_memory().unwrap();
        // The thread is held on a first call, and known to be in it,
        // while a second one is sent and its caller leaves: the second
        // call's result is then released on the database thread, never
        // here.
        let (hold, held) = mpsc::channel::<()>();
        let (holding, is_held) = mpsc::channel::<()>();
        let waiting = {
            let db = db.clone();
            thread::spawn(move || {
                db.call_blocking(move |_| {
                    holding.send(())?;
                    Ok(held.recv()?)
                })
            })
        };
        is_held.recv().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(async {
            tokio::select! {
                biased;
                _ = db.call(|_| Ok(Unsent)) => unreachable!("the thread is held"),
                _ = std::future::ready(()) => {}
            }
        });
        hold.send(()).unwrap();
        waiting.join().unwrap().unwrap();
        // The second call ran, its result was released on the thread with
        // a panic, and the thread still answers.
        let tags: i64 = db
            .call_blocking(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(tags, 0);
    }

    #[test]
    fn refuses_a_database_from_the_future() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", 999).unwrap();
        assert!(migrate(&mut conn, Personality::Sonarr).is_err());
    }

    #[test]
    fn radarr_has_its_own_schema_over_the_shared_tables() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, Personality::Radarr).unwrap();
        migrate(&mut conn, Personality::Radarr).unwrap();
        let has = |table: &str| -> bool {
            conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [table],
                |r| r.get(0),
            )
            .unwrap()
        };
        for table in [
            "movies",
            "movie_metadata",
            "movie_files",
            "tags",
            "providers",
            "commands",
            "sequences",
            "update_history",
        ] {
            assert!(has(table), "{table}");
        }
        for table in ["series", "episodes", "scene_mappings"] {
            assert!(!has(table), "{table}");
        }
    }

    /// Prowlarr's schema 2 on a database of schema 1 with an indexer's
    /// cookies: they still load, with no solver's user agent (#155).
    #[test]
    fn prowlarr_solver_user_agents_keep_the_cookies_of_schema_1() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(PROWLARR_MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute(
            "INSERT INTO provider_status (kind, provider_id, cookies, cookies_expiration_date)
             VALUES ('indexer', 3, '{\"cf_clearance\":\"x\"}', '2099-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        migrate(&mut conn, Personality::Prowlarr).unwrap();
        let v: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, 2);
        let (cookies, until) = crate::store::prowlarr::indexer_cookies(&conn, 3).unwrap();
        assert_eq!(cookies.as_deref(), Some(r#"{"cf_clearance":"x"}"#));
        assert!(until.is_some());
        let stored = crate::store::prowlarr::solver_user_agents(&conn, 3).unwrap();
        assert_eq!(stored.agents, None);
        assert_eq!(stored.cookies.as_deref(), Some(r#"{"cf_clearance":"x"}"#));
    }

    /// Radarr's migration 243 on a database Unarr wrote before it: the
    /// flat media info becomes one entry per stream, as the original
    /// migrates it (its fixture `mediainfo_multiple_streamsFixture`), and
    /// the movies' metadata is marked stale.
    #[test]
    fn radarr_media_info_moves_to_streams() {
        let mut conn = Connection::open_in_memory().unwrap();
        let before = RADARR_MIGRATIONS
            .iter()
            .position(|m| *m == RADARR_MEDIA_INFO_STREAMS)
            .unwrap();
        for sql in &RADARR_MIGRATIONS[..before] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", before as i64).unwrap();
        conn.execute(
            "INSERT INTO movie_metadata (id, tmdb_id, title, status, last_info_sync)
             VALUES (1, 603, 'The Matrix', 'released', '2026-11-20T10:00:00Z')",
            [],
        )
        .unwrap();
        let rows = [
            (
                1,
                Some(
                    r#"{"schemaRevision":11,"audioFormat":"truehd","audioCodecID":"[0][0][0][0]","audioProfile":"Dolby TrueHD + Dolby Atmos","audioBitrate":224000,"audioChannels":2,"audioChannelPositions":"stereo","audioStreamCount":2,"audioLanguages":["eng","rum"],"subtitles":["ger","eng","rum"],"scanType":"Progressive"}"#,
                ),
            ),
            (2, None),
            (
                3,
                Some(r#"{"audioLanguages":"eng/rum","subtitles":"ger/eng/rum","schemaRevision":13}"#),
            ),
            (4, Some("not json")),
            (5, Some(r#"{"videoFormat":"h264"}"#)),
            (
                6,
                Some(r#"{"audioStreams":[{"language":"eng"}],"subtitleStreams":[]}"#),
            ),
        ];
        for (id, info) in rows {
            conn.execute(
                "INSERT INTO movie_files (id, movie_id, relative_path, date_added, media_info)
                 VALUES (?1, 1, 'm.mkv', '2026-01-01T00:00:00Z', ?2)",
                rusqlite::params![id, info],
            )
            .unwrap();
        }
        migrate(&mut conn, Personality::Radarr).unwrap();
        let info = |id: i64| -> Option<serde_json::Value> {
            conn.query_row("SELECT media_info FROM movie_files WHERE id = ?1", [id], |r| {
                r.get::<_, Option<String>>(0)
            })
            .unwrap()
            .map(|s| serde_json::from_str(&s).unwrap())
        };
        let migrated = info(1).unwrap();
        assert_eq!(
            migrated["audioStreams"],
            serde_json::json!([
                {"language": "eng", "format": "truehd", "codecId": "[0][0][0][0]",
                 "profile": "Dolby TrueHD + Dolby Atmos", "bitrate": 224000, "channels": 2,
                 "channelPositions": "stereo"},
                {"language": "rum"}
            ])
        );
        assert_eq!(
            migrated["subtitleStreams"],
            serde_json::json!([{"language": "ger"}, {"language": "eng"}, {"language": "rum"}])
        );
        for gone in [
            "audioLanguages",
            "audioFormat",
            "audioCodecID",
            "audioProfile",
            "audioBitrate",
            "audioChannels",
            "audioChannelPositions",
            "subtitles",
        ] {
            assert!(migrated.get(gone).is_none(), "{gone}");
        }
        assert_eq!(migrated["audioStreamCount"], 2);
        assert_eq!(migrated["scanType"], "Progressive");
        assert_eq!(info(2), None, "no media info stays none");
        assert_eq!(info(3), None, "lists that are not lists: dropped, probed again");
        assert_eq!(info(4), None, "not JSON: dropped, probed again");
        assert_eq!(
            info(5),
            Some(serde_json::json!({"videoFormat": "h264"})),
            "neither list: left"
        );
        assert_eq!(
            info(6),
            Some(serde_json::json!({"audioStreams": [{"language": "eng"}], "subtitleStreams": []})),
            "already migrated: left"
        );
        let synced: String = conn
            .query_row(
                "SELECT last_info_sync FROM movie_metadata WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(synced, "2026-01-01T00:00:00Z");
    }

    #[test]
    fn the_shared_tables_are_the_same_in_both_schemas() {
        let schema = |personality| {
            let mut conn = Connection::open_in_memory().unwrap();
            migrate(&mut conn, personality).unwrap();
            let mut stmt = conn
                .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'table' ORDER BY name")
                .unwrap();
            let rows: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            rows
        };
        let sonarr = schema(Personality::Sonarr);
        let radarr = schema(Personality::Radarr);
        // quality_profiles is shared and then altered by Radarr.
        for table in [
            "meta",
            "tags",
            "root_folders",
            "quality_definitions",
            "custom_formats",
            "providers",
            "config",
            "delay_profiles",
            "release_profiles",
            "remote_path_mappings",
            "custom_filters",
            "auto_tagging",
            "users",
            "scheduled_tasks",
            "provider_status",
            "commands",
            "sequences",
            "import_list_status",
        ] {
            let find =
                |rows: &[(String, String)]| rows.iter().find(|(n, _)| n == table).map(|(_, s)| s.clone());
            assert_eq!(find(&sonarr), find(&radarr), "{table}");
            assert!(find(&sonarr).is_some(), "{table}");
        }
    }

    #[test]
    fn a_radarr_database_with_sonarr_tables_is_refused() {
        let dir = std::env::temp_dir().join(format!("unarr-db-clone-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("unarr-radarr.db");
        let _ = std::fs::remove_file(&path);
        // What `--personalities radarr` left behind before the sets were split.
        Db::open(&path, Personality::Sonarr).unwrap().close();
        let err = Db::open(&path, Personality::Radarr).unwrap_err().to_string();
        assert!(err.contains("another application's tables"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `close` of the last handle returns once the connection is closed:
    /// SQLite has checkpointed the WAL and deleted it. Another handle keeps
    /// the database open.
    #[test]
    fn closing_the_last_handle_waits_for_the_connection() {
        let file = TempDb::new("close");
        let wal = format!("{}-wal", file.0.display());
        let db = Db::open(&file.0, Personality::Sonarr).unwrap();
        db.call_blocking(|conn| crate::store::config::set_meta(conn, "test.state", "written"))
            .unwrap();
        let other = db.clone();
        db.close();
        assert!(Path::new(&wal).exists());
        other.close();
        assert!(!Path::new(&wal).exists());
        let db = Db::open(&file.0, Personality::Sonarr).unwrap();
        let state = db
            .call_blocking(|conn| crate::store::config::meta(conn, "test.state"))
            .unwrap();
        assert_eq!(state.as_deref(), Some("written"));
    }

    #[tokio::test]
    async fn runs_closures_on_the_db_thread() {
        let db = Db::open_in_memory().unwrap();
        let n: i64 = db
            .call(|conn| Ok(conn.query_row("SELECT 1 + 1", [], |r| r.get(0))?))
            .await
            .unwrap();
        assert_eq!(n, 2);
        let m: i64 = db
            .call_blocking(|conn| Ok(conn.query_row("SELECT 2 + 2", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(m, 4);
    }

    /// A file database of its own, removed with its WAL when dropped.
    struct TempDb(std::path::PathBuf);
    impl TempDb {
        fn new(test: &str) -> TempDb {
            let path = std::env::temp_dir().join(format!("unarr-db-{}-{test}.db", std::process::id()));
            let me = TempDb(path);
            me.remove();
            me
        }
        fn remove(&self) {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
            }
        }
    }
    impl Drop for TempDb {
        fn drop(&mut self) {
            self.remove();
        }
    }

    /// A write the thread makes while `vacuum_aside` runs is waited for
    /// and lands; the `VACUUM` ends too.
    #[test]
    fn a_write_during_the_vacuum_aside_succeeds() {
        let file = TempDb::new("vacuum-write");
        let db = Db::open(&file.0, Personality::Lidarr).unwrap();
        // Enough pages for the VACUUM to last a while.
        db.call_blocking(|conn| {
            let tx = conn.transaction()?;
            for i in 0..20_000 {
                tx.execute(
                    "INSERT INTO tags (label) VALUES (?1)",
                    [format!("tag-{i:06}-{}", "x".repeat(200))],
                )?;
            }
            tx.execute("DELETE FROM tags WHERE id % 2 = 0", [])?;
            tx.commit()?;
            Ok(())
        })
        .unwrap();
        let aside = db.clone();
        let vacuum = std::thread::spawn(move || aside.vacuum_aside());
        let mut written = 0;
        while !vacuum.is_finished() || written == 0 {
            db.call_blocking(|conn| {
                let tx = conn.transaction()?;
                let n: i64 = tx.query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))?;
                tx.execute("INSERT INTO tags (label) VALUES (?1)", [format!("during-{n}")])?;
                tx.commit()?;
                Ok(())
            })
            .unwrap();
            conn_write(&db);
            written += 1;
        }
        vacuum.join().unwrap().unwrap();
        let during: i64 = db
            .call_blocking(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM tags WHERE label LIKE 'during-%' OR label LIKE 'plain-%'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(during, 2 * written);
    }

    fn conn_write(db: &Db) {
        db.call_blocking(|conn| {
            Ok(conn.execute(
                "INSERT INTO tags (label) VALUES ('plain-' || hex(randomblob(8)))",
                [],
            )?)
        })
        .unwrap();
    }

    /// The thread's transaction that reads and then writes, while another
    /// connection holds the lock and then commits, waits for it instead of
    /// failing on a stale snapshot, as a deferred one would.
    #[test]
    fn a_transaction_waits_for_another_connections_commit() {
        let file = TempDb::new("immediate");
        let db = Db::open(&file.0, Personality::Lidarr).unwrap();
        let other = Connection::open(&file.0).unwrap();
        other
            .execute_batch("BEGIN IMMEDIATE; INSERT INTO tags (label) VALUES ('other');")
            .unwrap();
        let (begun_tx, begun_rx) = std::sync::mpsc::channel();
        let release = std::thread::spawn(move || {
            begun_rx.recv().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        begun_tx.send(()).unwrap();
        let seen = db
            .call_blocking(|conn| {
                let tx = conn.transaction()?;
                let n: i64 = tx.query_row("SELECT COUNT(*) FROM tags WHERE label = 'other'", [], |r| {
                    r.get(0)
                })?;
                tx.execute("INSERT INTO tags (label) VALUES ('mine')", [])?;
                tx.commit()?;
                Ok(n)
            })
            .unwrap();
        release.join().unwrap();
        assert_eq!(seen, 1, "the transaction began after the other commit");
    }
}
