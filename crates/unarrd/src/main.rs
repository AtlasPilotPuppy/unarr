use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::Parser;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use unarr_api::{AppState, Lifecycle, LogBuffer, LogFiles, ProcessLog, RuntimeInfo, Settings};
use unarr_core::config::{AuthenticationMethod, AuthenticationRequired, HostConfig, LogLevel};
use unarr_core::{Db, Personality};

#[cfg(test)]
#[path = "../../unarr-core/tests/common/callsites.rs"]
mod callsites;
mod console;

/// The allocator of the static musl build, the one the image ships. musl's
/// own takes one lock for every allocation, so the threads that serve
/// requests at the same time wait on each other; jemalloc's do not
/// (docs/DESIGN.md, section 21.6). A glibc build keeps glibc's, whose arenas
/// are measured in `docs/originals-comparison.md`.
#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

/// jemalloc's settings, which it reads before `main`: a background thread
/// returns the freed pages, four arenas rather than four per core, and pages
/// are returned a second after they were freed rather than ten. Against
/// jemalloc's defaults, measured: the same speed, the peak under load a
/// third lower. `_RJEM_MALLOC_CONF` in the environment still overrides
/// any of them.
#[cfg(target_env = "musl")]
#[export_name = "_rjem_malloc_conf"]
static JEMALLOC_CONF: JemallocConf =
    JemallocConf(c"background_thread:true,narenas:4,dirty_decay_ms:1000,muzzy_decay_ms:0".as_ptr());

/// `const char *malloc_conf`, which a static cannot hold as a raw pointer.
#[cfg(target_env = "musl")]
#[repr(transparent)]
struct JemallocConf(*const std::ffi::c_char);

// The pointer is to a literal, never written.
#[cfg(target_env = "musl")]
unsafe impl Sync for JemallocConf {}

/// Unarr daemon: a lightweight, API-compatible replacement for Sonarr, Radarr, Prowlarr and Lidarr.
#[derive(Parser, Debug)]
#[command(name = "unarrd", version, about)]
struct Args {
    /// Address to bind each personality to. Defaults to the BindAddress of
    /// its config.xml (`*` meaning every address); the port comes from there too.
    #[arg(long, env = "UNARR_BIND")]
    bind: Option<String>,

    /// Personalities to run.
    #[arg(long, env = "UNARR_PERSONALITIES", value_delimiter = ',', default_values = ["sonarr"])]
    personalities: Vec<String>,

    /// Directory holding Unarr's databases and configuration, one
    /// sub-directory per personality.
    #[arg(long, env = "UNARR_CONFIG", default_value = "/config", global = true)]
    data: PathBuf,

    /// Directory with the original application's config.xml and database to
    /// import on first start. Defaults to the personality's data directory,
    /// then to --data itself (a Sonarr /config mounted as is). With several
    /// personalities, give one directory per original (repeat the option,
    /// or separate them with commas): each personality takes the one that
    /// holds its database.
    #[arg(long, env = "UNARR_IMPORT_FROM", value_delimiter = ',')]
    import_from: Vec<PathBuf>,

    /// The ffprobe binary for media info; `ffprobe` on the PATH when unset.
    #[arg(long, env = "UNARR_FFPROBE")]
    ffprobe: Option<PathBuf>,

    /// The fpcalc binary for Lidarr's audio fingerprints; `fpcalc` on the
    /// PATH when unset.
    #[arg(long, env = "UNARR_FPCALC")]
    fpcalc: Option<PathBuf>,
    /// Minutes Prowlarr keeps an indexer's answer to a search, to answer
    /// the same search again without asking the indexer; 0 turns it off.
    #[arg(long, env = "UNARR_SEARCH_CACHE_MINUTES", default_value_t = 15)]
    search_cache_minutes: u64,
    /// Calls Prowlarr sends to one FlareSolverr proxy at a time; the
    /// others wait their turn within their own timeout. 0 is the default.
    #[arg(long, env = "UNARR_PROWLARR_FLARESOLVERR_CONCURRENCY", default_value_t = 1)]
    prowlarr_flaresolverr_concurrency: usize,

    /// Minutes between Sonarr's backlog searches, which search a few
    /// missing and cutoff-unmet episodes each time; 0 turns them off.
    #[arg(long, env = "UNARR_SONARR_BACKLOG_MINUTES", default_value_t = unarr_core::commands::backlog::DEFAULT_MINUTES)]
    sonarr_backlog_minutes: u32,
    /// Searches per Sonarr backlog run (a season's missing episodes count
    /// as one).
    #[arg(long, env = "UNARR_SONARR_BACKLOG_COUNT", default_value_t = unarr_core::commands::backlog::DEFAULT_COUNT, value_parser = clap::value_parser!(u32).range(1..))]
    sonarr_backlog_count: u32,
    /// Minutes between Radarr's backlog searches; 0 turns them off.
    #[arg(long, env = "UNARR_RADARR_BACKLOG_MINUTES", default_value_t = unarr_core::commands::backlog::DEFAULT_MINUTES)]
    radarr_backlog_minutes: u32,
    /// Movies searched per Radarr backlog run.
    #[arg(long, env = "UNARR_RADARR_BACKLOG_COUNT", default_value_t = unarr_core::commands::backlog::DEFAULT_COUNT, value_parser = clap::value_parser!(u32).range(1..))]
    radarr_backlog_count: u32,
    /// Minutes between Lidarr's backlog searches; 0 turns them off.
    #[arg(long, env = "UNARR_LIDARR_BACKLOG_MINUTES", default_value_t = unarr_core::commands::backlog::DEFAULT_MINUTES)]
    lidarr_backlog_minutes: u32,
    /// Albums searched per Lidarr backlog run.
    #[arg(long, env = "UNARR_LIDARR_BACKLOG_COUNT", default_value_t = unarr_core::commands::backlog::DEFAULT_COUNT, value_parser = clap::value_parser!(u32).range(1..))]
    lidarr_backlog_count: u32,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Ask the daemon running on this machine whether it answers: `GET
    /// /ping` on every personality, exit status 0 when all do. What a
    /// container's health check runs; the image has no shell and no curl.
    Healthcheck,
}

/// The file in the data directory where the daemon says, once every
/// personality listens, which ones it runs and where: a line each, its
/// name, the address, the URL base. What the health check asks, and all
/// it knows: it is another process, which sees neither the arguments the
/// daemon was started with nor the settings in force (a port or a URL
/// base saved in the interface applies at the next start).
const LISTENING_FILE: &str = "listening";

/// Next to it, the personalities that did not start, one name per line;
/// absent when all did. The health check reports each as unhealthy: the
/// others serve, and whoever watches the container is told one does not.
const DOWN_FILE: &str = "down";

/// A personality as the daemon serves it.
type Listening = (String, SocketAddr, String);

fn write_down(data: &Path, names: &[String]) -> std::io::Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    std::fs::write(data.join(DOWN_FILE), names.join("\n") + "\n")
}

/// The personalities the daemon said it could not start.
fn down(data: &Path) -> Vec<String> {
    std::fs::read_to_string(data.join(DOWN_FILE))
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn write_listening(data: &Path, personalities: &[Listening]) -> std::io::Result<()> {
    let text: String = personalities
        .iter()
        .map(|(name, addr, url_base)| format!("{name} {addr} {url_base}\n"))
        .collect();
    std::fs::write(data.join(LISTENING_FILE), text)
}

/// The personalities the daemon said it serves, each with the address to
/// reach it at from this machine and its URL base.
fn listening(data: &Path) -> anyhow::Result<Vec<Listening>> {
    let file = data.join(LISTENING_FILE);
    let text = std::fs::read_to_string(&file)
        .with_context(|| format!("the daemon has not started listening yet ({})", file.display()))?;
    let mut out = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut fields = line.split_whitespace();
        let name = fields.next().unwrap_or("").to_string();
        let mut addr: SocketAddr = fields
            .next()
            .unwrap_or("")
            .parse()
            .with_context(|| format!("{} holds a line without an address: {line:?}", file.display()))?;
        // Listening on every address is, from here, listening on the loopback.
        if addr.ip().is_unspecified() {
            addr.set_ip(match addr.ip() {
                std::net::IpAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
                std::net::IpAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
            });
        }
        out.push((name, addr, fields.next().unwrap_or("").to_string()));
    }
    anyhow::ensure!(!out.is_empty(), "{} names no personality", file.display());
    Ok(out)
}

/// `GET <base>/ping` over a plain connection: whether the daemon answers
/// 200 with its `{"status":"OK"}`. The body counts: the web interface
/// answers 200 to paths it does not know, so a 200 alone proves nothing.
/// By hand, so that no proxy setting and no runtime stands between the
/// check and the daemon.
fn ping(addr: SocketAddr, url_base: &str, timeout: std::time::Duration) -> anyhow::Result<()> {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    // In one piece: there is no reason to make the daemon wait for the rest.
    let request = format!("GET {url_base}/ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes())?;
    // The answer is a few hundred bytes; what is not is not the ping's.
    let mut answer = Vec::new();
    stream.take(8 * 1024).read_to_end(&mut answer)?;
    let answer = String::from_utf8_lossy(&answer);
    let status = answer.lines().next().unwrap_or("").to_string();
    anyhow::ensure!(
        status.split_whitespace().nth(1) == Some("200"),
        "answered {:?}",
        status
    );
    let body = answer.split_once("\r\n\r\n").map(|(_, body)| body).unwrap_or("");
    let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    anyhow::ensure!(
        compact == r#"{"status":"OK"}"#,
        "answered 200 with something that is not the ping's answer"
    );
    Ok(())
}

/// The `healthcheck` command: one line per personality the daemon runs,
/// and whether all of them answered.
fn healthcheck(data: &Path) -> bool {
    let personalities = match listening(data) {
        Ok(personalities) => personalities,
        Err(e) => {
            eprintln!("{e:#}");
            return false;
        }
    };
    let mut healthy = true;
    for name in down(data) {
        eprintln!("{name}: did not start; its log and the daemon's say why");
        healthy = false;
    }
    for (name, addr, url_base) in personalities {
        // Short enough for several personalities to be asked within the
        // time a container's health check is given.
        match ping(addr, &url_base, std::time::Duration::from_secs(3)) {
            Ok(()) => println!("{name}: ok"),
            Err(e) => {
                eprintln!("{name}: http://{addr}{url_base}/ping: {e:#}");
                healthy = false;
            }
        }
    }
    healthy
}

fn parse_personality(s: &str) -> anyhow::Result<Personality> {
    Ok(match s.to_ascii_lowercase().as_str() {
        "sonarr" => Personality::Sonarr,
        "radarr" => Personality::Radarr,
        "lidarr" => Personality::Lidarr,
        "prowlarr" => Personality::Prowlarr,
        other => anyhow::bail!("unknown personality {other:?}"),
    })
}

fn personality_dir(personality: Personality) -> &'static str {
    match personality {
        Personality::Sonarr => "sonarr",
        Personality::Radarr => "radarr",
        Personality::Lidarr => "lidarr",
        Personality::Prowlarr => "prowlarr",
    }
}

/// A 32-character hex API key, as the originals generate. Without a source
/// of randomness there is no safe key, so starting up fails.
fn generate_api_key() -> anyhow::Result<String> {
    unarr_core::random::hex::<16>().context("making the API key")
}

/// Where the original application's files are, if anywhere.
fn legacy_source(
    personality: Personality,
    own_dir: &Path,
    data: &Path,
    explicit: &[PathBuf],
) -> Option<PathBuf> {
    // Each original has a folder of its own: among those given, this
    // personality's is the one holding its database.
    let candidates: Vec<PathBuf> = if explicit.is_empty() {
        vec![own_dir.to_path_buf(), data.to_path_buf()]
    } else {
        explicit.to_vec()
    };
    candidates
        .into_iter()
        .find(|dir| dir.join(personality.legacy_db_file()).is_file())
}

/// Whether this personality's database was imported from an original: the
/// importer records where the data came from. A blank first start creates the
/// database too, so the file's existence says nothing.
fn already_imported(personality: Personality, own_dir: &Path) -> anyhow::Result<bool> {
    let path = own_dir.join(personality.db_file());
    if !path.is_file() {
        return Ok(false);
    }
    let db = Db::open(&path, personality)?;
    Ok(db
        .call_blocking(|conn| unarr_core::store::config::meta(conn, "source.app"))?
        .is_some())
}

/// For the check of `--import-from`, which is about the folders given: a
/// database that cannot be opened is not that check's to report. The start
/// of its personality does, and leaves the others to start.
fn imported_or_unreadable(personality: Personality, data: &Path) -> bool {
    already_imported(personality, &data.join(personality_dir(personality))).unwrap_or(true)
}

/// With `--import-from`, every selected personality was imported already or
/// finds its original's database in one of the folders given, and every
/// folder given holds the database of a selected personality unless that
/// one was imported already. Otherwise a typo in a path, or a folder still
/// empty (Docker creates a missing bind-mount source), would start a blank
/// installation with a new API key and no login, and silently at that:
/// one personality imported earlier does not vouch for another.
fn check_import_source(
    import_from: &[PathBuf],
    personalities: &[Personality],
    data: &Path,
) -> anyhow::Result<()> {
    for p in personalities {
        let present = import_from
            .iter()
            .any(|dir| dir.join(p.legacy_db_file()).is_file());
        anyhow::ensure!(
            present || imported_or_unreadable(*p, data),
            "{}: no {} in {} and nothing imported yet; check the path, or leave {} out of the personalities",
            p.app_name(),
            p.legacy_db_file(),
            import_from
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            p.app_name().to_lowercase()
        );
    }
    let expected: Vec<&str> = personalities.iter().map(|p| p.legacy_db_file()).collect();
    for dir in import_from {
        let mut found = false;
        for p in personalities {
            if dir.join(p.legacy_db_file()).is_file() || imported_or_unreadable(*p, data) {
                found = true;
            }
        }
        anyhow::ensure!(
            found,
            "--import-from {}: no {} found there and nothing imported yet; check the path",
            dir.display(),
            expected.join(" or ")
        );
    }
    Ok(())
}

/// Written next to a `config.xml` Unarr itself wrote (generated blank, or
/// copied from an original), so a later start can tell such a file from an
/// original the user put, or mounted, in Unarr's folder.
const WRITTEN_BY_UNARR: &str = ".config.xml.unarr";

/// The personality's `config.xml`: its own once an import happened, else the
/// original's (replacing a generated one: a blank first start must not keep
/// a fresh key and no login once the real installation is pointed at), else a
/// new one. An original is read in place and never rewritten: Unarr keeps
/// only the settings it understands, and the user may move back.
fn load_or_create_config(
    personality: Personality,
    own_dir: &Path,
    legacy: Option<&Path>,
    imported: bool,
) -> anyhow::Result<HostConfig> {
    let own = own_dir.join("config.xml");
    let marker = own_dir.join(WRITTEN_BY_UNARR);
    let legacy_xml = legacy.map(|d| d.join("config.xml")).filter(|p| p.is_file());
    if own.is_file() && (imported || legacy_xml.is_none()) {
        return unarr_import::config_xml::read(&own, personality.default_port());
    }
    if let Some(legacy_xml) = legacy_xml {
        let cfg = unarr_import::config_xml::read(&legacy_xml, personality.default_port())?;
        if own.is_file() {
            if same_file(&own, &legacy_xml) {
                // The original lives in Unarr's own folder: use it as it is.
                tracing::info!(path = %own.display(), "using the original config.xml in place");
                return Ok(cfg);
            }
            if !marker.is_file() {
                tracing::warn!(
                    path = %own.display(),
                    original = %legacy_xml.display(),
                    "keeping the config.xml already here, which Unarr did not write; the original is not copied over it (delete this file to take the original's settings)"
                );
                return unarr_import::config_xml::read(&own, personality.default_port());
            }
            tracing::warn!(
                from = %legacy_xml.display(),
                "replacing the config.xml generated by an earlier start with the imported one"
            );
        } else {
            tracing::info!(from = %legacy_xml.display(), "imported config.xml");
        }
        std::fs::write(&own, unarr_import::config_xml::render(&cfg))?;
        std::fs::write(&marker, "")?;
        return Ok(cfg);
    }
    let cfg = HostConfig {
        bind_address: "*".into(),
        port: personality.default_port(),
        ssl_port: 9898,
        enable_ssl: false,
        launch_browser: false,
        api_key: generate_api_key()?,
        authentication_method: AuthenticationMethod::None,
        authentication_required: AuthenticationRequired::Enabled,
        allowed_hosts: String::new(),
        trusted_networks: String::new(),
        branch: "main".into(),
        log_level: "info".into(),
        ssl_cert_path: String::new(),
        ssl_cert_password: String::new(),
        ssl_key_path: String::new(),
        oidc: unarr_core::config::OidcSettings::default(),
        url_base: String::new(),
        instance_name: None,
        analytics_enabled: false,
        theme: "auto".into(),
        trust_cgnat_ip_addresses: false,
        console_log_level: String::new(),
        console_log_format: unarr_core::config::ConsoleLogFormat::Standard,
        legacy_user: None,
    };
    tracing::info!(path = %own.display(), "no config.xml found, writing a new one");
    std::fs::write(&own, unarr_import::config_xml::render(&cfg))?;
    std::fs::write(&marker, "")?;
    Ok(cfg)
}

/// The `config.xml` a saved `config/host` is written into: the one in
/// Unarr's own folder when Unarr wrote it (the marker is there), it is a
/// file of its own (not a link) and it is not the original's read in place.
/// `None` otherwise: an original's file is never rewritten.
fn own_config_file(own_dir: &Path, legacy: Option<&Path>) -> Option<PathBuf> {
    let own = own_dir.join("config.xml");
    let regular = std::fs::symlink_metadata(&own).is_ok_and(|m| m.file_type().is_file());
    let original = legacy.is_some_and(|d| same_file(&own, &d.join("config.xml")));
    (regular && own_dir.join(WRITTEN_BY_UNARR).is_file() && !original).then_some(own)
}

/// Host settings saved through the API, laid over those of `config.xml`.
/// With a file of Unarr's own (`config_file`), those an earlier Unarr kept
/// in the database are written into it once and removed from the
/// database: from then on the file says what the page says, and a hand
/// edit of it takes effect at the next start. With an original's file,
/// they stay in the database and are laid over it at every start.
fn take_saved_host_settings(
    db: &Db,
    host: &mut HostConfig,
    config_file: Option<&Path>,
) -> anyhow::Result<()> {
    use unarr_api::routes::settings_writes as w;
    let saved = db.call_blocking(|conn| unarr_core::store::config::meta(conn, w::HOST_OVERRIDES))?;
    let overrides = w::parse_saved_host_overrides(saved.as_deref());
    if overrides.is_empty() {
        return Ok(());
    }
    if let Some(path) = config_file {
        // Every one: the file must say what the database said.
        match w::write_host_settings(path, host, &overrides, false) {
            Ok(()) => {
                db.call_blocking(|conn| unarr_core::store::config::delete_meta(conn, w::HOST_OVERRIDES))?;
                tracing::info!(path = %path.display(), "moved the host settings saved in the database into config.xml");
            }
            Err(e) => tracing::warn!(
                path = %path.display(),
                error = %format!("{e:#}"),
                "could not write the saved host settings into config.xml; they stay in the database"
            ),
        }
    }
    w::apply_host_overrides(host, &overrides);
    Ok(())
}

/// Whether two paths name one file, through symlinks and `..`.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// What `main` needs to serve one personality.
struct Opened {
    state: AppState,
    bind: String,
    port: u16,
}

/// The database files, with SQLite's write-ahead log and its index.
const DB_SUFFIXES: [&str; 3] = ["", "-wal", "-shm"];

fn before_restore(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".before-restore");
    path.with_file_name(name)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Take up a restore the API staged in `<own dir>/restore` (see
/// `unarr_core::backup`). The current database and `config.xml` are set
/// aside as `*.before-restore` first. A backup of Unarr's own replaces the
/// database right here; for a backup the original application wrote, the
/// folder is returned: the importer reads it into a blank database, as on a
/// first start.
fn begin_restore(personality: Personality, own_dir: &Path) -> anyhow::Result<Option<PathBuf>> {
    let dir = own_dir.join(unarr_core::backup::RESTORE_DIR);
    if !dir.is_dir() {
        return Ok(None);
    }
    let own_db = dir.join(personality.db_file());
    let original_db = dir.join(personality.legacy_db_file());
    if !own_db.is_file() && !original_db.is_file() {
        tracing::warn!(path = %dir.display(), "the staged restore holds no database; ignoring it");
        set_restore_aside(&dir);
        return Ok(None);
    }

    let db = own_dir.join(personality.db_file());
    let kept = before_restore(&db);
    for suffix in DB_SUFFIXES {
        let (from, to) = (with_suffix(&db, suffix), with_suffix(&kept, suffix));
        let _ = std::fs::remove_file(&to);
        if from.exists() {
            set_aside(&from, &to).with_context(|| format!("setting {} aside", from.display()))?;
        }
    }
    let config = own_dir.join("config.xml");
    let _ = std::fs::remove_file(before_restore(&config));
    if config.is_file() {
        std::fs::copy(&config, before_restore(&config))?;
    }

    if !own_db.is_file() {
        tracing::info!(from = %original_db.display(), "restoring a backup of the original application through the importer");
        return Ok(Some(dir));
    }
    std::fs::rename(&own_db, &db).with_context(|| format!("moving {} into place", own_db.display()))?;
    // Unarr's own settings file comes back with its database; an original
    // read in place is never rewritten.
    let staged_config = dir.join("config.xml");
    if staged_config.is_file() && (!config.is_file() || own_dir.join(WRITTEN_BY_UNARR).is_file()) {
        std::fs::copy(&staged_config, &config)?;
        std::fs::write(own_dir.join(WRITTEN_BY_UNARR), "")?;
    }
    let _ = std::fs::remove_dir_all(&dir);
    tracing::info!(kept = %kept.display(), "restored the database from the staged backup");
    Ok(None)
}

/// Move a database file to `to`. A file gone by now was not there to keep:
/// SQLite deletes its `-wal` and `-shm` when the last connection closes,
/// and a connection dropped just before may still be closing.
fn set_aside(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Move a restore that cannot be applied out of the way, so the next start
/// does not try it again.
fn set_restore_aside(dir: &Path) {
    let failed = dir.with_file_name(format!("{}.failed", unarr_core::backup::RESTORE_DIR));
    let _ = std::fs::remove_dir_all(&failed);
    if let Err(e) = std::fs::rename(dir, &failed) {
        tracing::warn!(error = %e, path = %dir.display(), "could not set the staged restore aside");
    }
}

/// Undo `begin_restore` after the importer failed: the previous database
/// and `config.xml` come back.
fn abandon_restore(personality: Personality, own_dir: &Path) -> anyhow::Result<()> {
    let db = own_dir.join(personality.db_file());
    let kept = before_restore(&db);
    for suffix in DB_SUFFIXES {
        let (to, from) = (with_suffix(&db, suffix), with_suffix(&kept, suffix));
        let _ = std::fs::remove_file(&to);
        if from.exists() {
            std::fs::rename(&from, &to).with_context(|| format!("putting {} back", to.display()))?;
        }
    }
    let config = own_dir.join("config.xml");
    if before_restore(&config).is_file() {
        std::fs::rename(before_restore(&config), &config)?;
    }
    set_restore_aside(&own_dir.join(unarr_core::backup::RESTORE_DIR));
    Ok(())
}

/// Open the personality's database and settings, importing the original's
/// from `legacy` when nothing was imported yet.
fn open_database(
    personality: Personality,
    own_dir: &Path,
    legacy: Option<&Path>,
) -> anyhow::Result<(Db, HostConfig)> {
    let db = Db::open(&own_dir.join(personality.db_file()), personality)?;
    match prepare_database(personality, own_dir, legacy, &db) {
        Ok(host) => Ok((db, host)),
        Err(e) => {
            // Closed before the caller moves the files (`abandon_restore`)
            // and opens them again.
            db.close();
            Err(e)
        }
    }
}

/// What `open_database` does once the database is open.
fn prepare_database(
    personality: Personality,
    own_dir: &Path,
    legacy: Option<&Path>,
    db: &Db,
) -> anyhow::Result<HostConfig> {
    let imported = db
        .call_blocking(|conn| unarr_core::store::config::meta(conn, "source.app"))?
        .is_some();
    let host = load_or_create_config(personality, own_dir, legacy, imported)?;

    if !imported {
        if let Some(src) = legacy {
            let source = src.join(personality.legacy_db_file());
            match personality {
                Personality::Sonarr => {
                    let report = unarr_import::sonarr::import(&source, db)?;
                    tracing::info!(
                        from = %src.display(),
                        migration = report.migration_version,
                        series = report.counts.get("Series").copied().unwrap_or(0),
                        episodes = report.counts.get("Episodes").copied().unwrap_or(0),
                        "imported legacy database"
                    );
                }
                Personality::Radarr => {
                    let report = unarr_import::radarr::import(&source, db)?;
                    tracing::info!(
                        from = %src.display(),
                        migration = report.migration_version,
                        movies = report.counts.get("Movies").copied().unwrap_or(0),
                        files = report.counts.get("MovieFiles").copied().unwrap_or(0),
                        "imported legacy database"
                    );
                }
                Personality::Prowlarr => {
                    let report = unarr_import::prowlarr::import(&source, db)?;
                    // A data directory imported in place holds the
                    // definitions the original fetched; a backup none.
                    let definitions = unarr_import::prowlarr::copy_definitions(src, own_dir)?;
                    tracing::info!(
                        from = %src.display(),
                        migration = report.migration_version,
                        indexers = report.counts.get("Indexers").copied().unwrap_or(0),
                        history = report.counts.get("History").copied().unwrap_or(0),
                        definitions,
                        "imported legacy database"
                    );
                }
                Personality::Lidarr => {
                    let report = unarr_import::lidarr::import(&source, db)?;
                    tracing::info!(
                        from = %src.display(),
                        migration = report.migration_version,
                        artists = report.counts.get("Artists").copied().unwrap_or(0),
                        albums = report.counts.get("Albums").copied().unwrap_or(0),
                        tracks = report.counts.get("Tracks").copied().unwrap_or(0),
                        files = report.counts.get("TrackFiles").copied().unwrap_or(0),
                        "imported legacy database"
                    );
                }
            }
        }
    }
    // What the originals make sure is there at every start: the quality
    // definitions, the default profiles of a database started from nothing,
    // the delay profile; Prowlarr's app sync profile.
    match personality {
        Personality::Sonarr => db.call_blocking(|conn| unarr_core::defaults::ensure(conn))?,
        Personality::Radarr => db.call_blocking(|conn| unarr_core::defaults::ensure_movies(conn))?,
        // `AppSyncProfileService`: the "Standard" profile of a database
        // started from nothing.
        Personality::Prowlarr => {
            db.call_blocking(|conn| unarr_core::store::prowlarr::ensure_default_app_sync_profile(conn))?
        }
        // The audio qualities, the quality and metadata profiles, the delay
        // profile and the metadata writers of a blank start.
        Personality::Lidarr => db.call_blocking(|conn| unarr_core::music::defaults::ensure(conn))?,
    }
    // `ProviderFactory.Handle(ApplicationStartedEvent)`: the providers of
    // every kind whose implementation is gone are removed, then
    // `MetadataFactory.InitializeProviders` adds the metadata consumers the
    // table lacks, disabled.
    if matches!(personality, Personality::Sonarr | Personality::Radarr) {
        db.call_blocking(move |conn| {
            unarr_api::routes::providers::remove_missing_implementations(conn, personality)?;
            unarr_api::routes::metadata_writes::insert_missing_consumers(conn, personality)
        })?;
    }
    if matches!(personality, Personality::Prowlarr | Personality::Lidarr) {
        db.call_blocking(move |conn| {
            unarr_api::routes::providers::remove_missing_implementations(conn, personality).map(|_| ())
        })?;
    }
    // `UserService.Handle(ApplicationStartedEvent)`: the user and password
    // of a `config.xml` from before Sonarr v3, when there is no user yet.
    let mut host = host;
    if let Some(legacy) = host.legacy_user.take() {
        if db.call_blocking(move |conn| unarr_api::ui::add_legacy_user(conn, &legacy))? {
            tracing::info!("the user named in config.xml (Username, Password) is now the user");
        }
    }
    Ok(host)
}

/// `open_database`, after taking up a restore staged before this start. A
/// restore that fails leaves the installation as it was.
fn open_restoring(
    personality: Personality,
    own_dir: &Path,
    legacy: Option<&Path>,
) -> anyhow::Result<(Db, HostConfig)> {
    let Some(staged) = begin_restore(personality, own_dir)? else {
        return open_database(personality, own_dir, legacy);
    };
    match open_database(personality, own_dir, Some(&staged)) {
        Ok(opened) => {
            let _ = std::fs::remove_dir_all(&staged);
            tracing::info!("restored the original application's backup");
            Ok(opened)
        }
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "the staged restore failed; keeping the previous database");
            abandon_restore(personality, own_dir)?;
            open_database(personality, own_dir, legacy)
        }
    }
}

fn open_personality(personality: Personality, args: &Args, logs: &LogBuffer) -> anyhow::Result<Opened> {
    let own_dir = args.data.join(personality_dir(personality));
    std::fs::create_dir_all(&own_dir).with_context(|| format!("creating {}", own_dir.display()))?;
    let legacy = legacy_source(personality, &own_dir, &args.data, &args.import_from);
    let (db, mut host) = open_restoring(personality, &own_dir, legacy.as_deref())?;

    let config_file = own_config_file(&own_dir, legacy.as_deref());
    take_saved_host_settings(&db, &mut host, config_file.as_deref())?;
    // The environment wins over both, and the listener must hear of it:
    // the port and the address are read here.
    host.apply_environment(personality.app_name(), std::env::vars());
    let port = host.port;
    if host.enable_ssl {
        tracing::warn!(
            ssl_port = host.ssl_port,
            "EnableSsl is on in config.xml but Unarr does not serve HTTPS yet; put a reverse proxy in front"
        );
    }
    // `*` is the originals' "every address".
    let bind = match args.bind.as_deref().unwrap_or(&host.bind_address) {
        "*" | "" => "0.0.0.0".to_string(),
        other => other.to_string(),
    };
    let settings = Settings::from_host_config(host, personality);
    let mut runtime = RuntimeInfo::detect(own_dir);
    runtime.config_file = config_file;
    // The posters the original already downloaded, copied once into Unarr's
    // own folder: refreshes write there, never into the original's.
    if let Some(covers) = legacy.map(|d| d.join("MediaCover")).filter(|d| d.is_dir()) {
        if !runtime.media_cover_dir.exists() {
            match copy_dir(&covers, &runtime.media_cover_dir) {
                Ok(n) => {
                    tracing::info!(files = n, from = %covers.display(), "copied the original's media covers")
                }
                Err(e) => {
                    tracing::warn!(error = %e, from = %covers.display(), "could not copy the original's media covers")
                }
            }
        }
    }
    Ok(Opened {
        state: AppState::new(personality, db, settings, runtime, logs.clone()),
        bind,
        port,
    })
}

/// Copy a directory tree, files only (no links followed); the number of
/// files copied.
fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<usize> {
    std::fs::create_dir_all(to)?;
    let mut copied = 0;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copied += copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// How long running commands get to finish at shutdown.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(7);

/// Ctrl+C, or SIGTERM as `docker stop` sends it.
async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("installing the SIGTERM handler");
        tokio::select! {
            _ = ctrl_c => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = ctrl_c.await;
    }
}

/// What the process logs at, from `RUST_LOG`; info without it.
fn log_filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())
}

/// The lines the libraries write through the `log` crate (html5ever's
/// "foster parenting not implemented" on every page a tracker serves,
/// rustls, tungstenite): their errors alone. The originals log nothing of
/// their own parsers and sockets; Unarr's own lines go through `tracing`
/// and are never `log` records.
fn library_log_filter() -> tracing_subscriber::filter::FilterFn<impl Fn(&tracing::Metadata<'_>) -> bool> {
    tracing_subscriber::filter::filter_fn(|m| {
        !matches!(m.name(), "log record" | "log event") || *m.level() <= tracing::Level::ERROR
    })
}

/// What a level of Settings > General (`info`, `debug`, `trace`) has
/// logged: Unarr's own code at that level, the libraries under it at info.
fn settings_filter(level: &str) -> tracing_subscriber::EnvFilter {
    match level.trim().to_ascii_lowercase().as_str() {
        // The request log goes under the originals' logger names.
        "trace" => "info,unarr=trace,Http=trace,HttpClient=trace,Api=trace".into(),
        "debug" => "info,unarr=debug,Api=debug".into(),
        _ => "info".into(),
    }
}

/// What the console and the files together need: the more verbose of the
/// two levels, as [`settings_filter`] spells it.
fn combined_filter(log_level: &str, console: LogLevel) -> tracing_subscriber::EnvFilter {
    let files = LogLevel::parse(log_level).unwrap_or(LogLevel::Info);
    match files.min(console) {
        LogLevel::Trace => settings_filter("trace"),
        LogLevel::Debug => settings_filter("debug"),
        _ => settings_filter("info"),
    }
}

/// The level of Settings > General as the log files know it.
fn settings_level(level: &str) -> tracing::level_filters::LevelFilter {
    match level.trim().to_ascii_lowercase().as_str() {
        "trace" => tracing::level_filters::LevelFilter::TRACE,
        "debug" => tracing::level_filters::LevelFilter::DEBUG,
        _ => tracing::level_filters::LevelFilter::INFO,
    }
}

/// Changes what a personality's dispatcher lets through.
type FilterHandle =
    tracing_subscriber::reload::Handle<tracing_subscriber::EnvFilter, tracing_subscriber::Registry>;

/// The console: `tracing`'s own lines or CLEF (see [`console`]), cleansed
/// of secrets like every other place a line goes to, and coloured only on
/// a terminal (`docker logs` and a redirected output get plain text).
fn console_layer<S>(
    console: &console::Console,
    personality: Option<Personality>,
) -> impl tracing_subscriber::Layer<S>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    use std::io::IsTerminal;
    console.layer(
        move || unarr_api::cleanse::Cleansing(std::io::stdout(), personality),
        std::io::stdout().is_terminal(),
    )
}

/// The format of the lines outside any personality before one has read
/// its settings: the first `<APP>__LOG__CONSOLEFORMAT` of the
/// personalities started that names one.
fn process_console_format(personalities: &[String]) -> unarr_core::config::ConsoleLogFormat {
    process_console_format_with(personalities, |name| std::env::var(name).ok())
}

/// [`process_console_format`], reading the environment through `var`.
fn process_console_format_with(
    personalities: &[String],
    var: impl Fn(&str) -> Option<String>,
) -> unarr_core::config::ConsoleLogFormat {
    personalities
        .iter()
        .filter_map(|name| parse_personality(name).ok())
        .find_map(|p| env_console_format(p, &var))
        .unwrap_or_default()
}

/// A personality's console format before it has read its settings: its
/// own `<APP>__LOG__CONSOLEFORMAT` alone, as the original reads
/// `SONARR__LOG__CONSOLEFORMAT` when it opens its console; another
/// personality's variable is not its own.
fn personality_console_format(personality: Personality) -> unarr_core::config::ConsoleLogFormat {
    env_console_format(personality, |name| std::env::var(name).ok()).unwrap_or_default()
}

/// `<APP>__LOG__CONSOLEFORMAT` of one personality, `Enum.TryParse` with
/// regard to case; `None` when unset or not a format.
fn env_console_format(
    personality: Personality,
    var: impl Fn(&str) -> Option<String>,
) -> Option<unarr_core::config::ConsoleLogFormat> {
    let name = format!("{}__LOG__CONSOLEFORMAT", personality.app_name().to_uppercase());
    var(&name).and_then(|v| unarr_core::config::ConsoleLogFormat::parse(&v, false))
}

/// What changes what a personality logs while it runs: the filter in
/// front of everything, the console's level and format, the level of its
/// recent lines, and its files.
struct LogControl {
    filter: FilterHandle,
    console: console::Console,
    recent: console::SharedLevel,
    files: LogFiles,
    /// The console of the lines outside any personality: it takes the
    /// format of whichever personality applied its settings last, so a
    /// format set only in `config.xml` reaches those lines too.
    process: Option<console::Console>,
}

impl LogControl {
    /// `ReconfigureLogging.Reconfigure`: the files and the recent lines at
    /// `LogLevel`, the console at its own level, in its format. With
    /// `RUST_LOG` set, the operator's word, only the format follows the
    /// settings.
    fn apply_host(&self, host: &HostConfig, rust_log: bool) {
        self.console.set_format(host.console_log_format);
        if let Some(process) = &self.process {
            process.set_format(host.console_log_format);
        }
        if rust_log {
            return;
        }
        if let Some(value) = host.unreadable_console_level() {
            tracing::warn!("ConsoleLogLevel {value:?} names no level (Trace, Debug, Info, Warn, Error, Fatal, Off, or Information, Warning, None); the console logs as if it were blank");
        }
        self.apply(&host.log_level, host.console_level());
    }

    fn apply(&self, log_level: &str, console_level: LogLevel) {
        self.files.set_level(settings_level(log_level));
        self.recent.set(settings_level(log_level));
        self.console.set_level(console::level_filter(console_level));
        if let Err(e) = self.filter.reload(combined_filter(log_level, console_level)) {
            tracing::warn!("The log level could not be changed: {e}");
        }
    }
}

/// Where a personality logs: the console, its recent lines (`GET /log`)
/// and its files; and what changes the level they log at.
fn personality_dispatch(
    logs: &LogBuffer,
    files: &LogFiles,
    filter: tracing_subscriber::EnvFilter,
    format: unarr_core::config::ConsoleLogFormat,
) -> (tracing::Dispatch, LogControl) {
    use tracing_subscriber::Layer;
    let (filter, handle) = tracing_subscriber::reload::Layer::new(filter);
    let console = console::Console::new(format);
    // Until the settings are read, what the filter in front lets through.
    let recent = console::SharedLevel::new(tracing::level_filters::LevelFilter::TRACE);
    let level = recent.clone();
    let dispatch = tracing::Dispatch::new(
        tracing_subscriber::registry()
            .with(filter)
            .with(library_log_filter())
            .with(console_layer(&console, logs.personality()))
            .with(
                logs.clone()
                    .with_filter(tracing_subscriber::filter::filter_fn(move |m| {
                        level.enabled(m.level())
                    })),
            )
            .with(files.clone()),
    );
    (
        dispatch,
        LogControl {
            filter: handle,
            console,
            recent,
            files: files.clone(),
            process: None,
        },
    )
}

/// The runtime a personality runs on. Every thread it starts, workers and
/// blocking ones alike, logs to `dispatch` for as long as it lives: that
/// is how a line lands in the files of the personality that logged it,
/// whichever task or library wrote it.
fn personality_runtime(name: &str, dispatch: &tracing::Dispatch) -> std::io::Result<tokio::runtime::Runtime> {
    let dispatch = dispatch.clone();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name(format!("unarr-{name}"))
        .on_thread_start(move || {
            // Never dropped: the thread keeps the dispatcher until it ends.
            std::mem::forget(tracing::dispatcher::set_default(&dispatch));
        })
        .build()
}

/// Open a personality and start serving it: its runtime, its state and
/// where it listens.
fn start(
    personality: Personality,
    args: &Args,
    name: &str,
    logs: &LogBuffer,
    dispatch: &tracing::Dispatch,
    control: LogControl,
) -> anyhow::Result<(tokio::runtime::Runtime, AppState, Listening)> {
    let runtime = personality_runtime(name, dispatch)
        .with_context(|| format!("starting the runtime for {personality:?}"))?;
    // This thread opens the personality and logs as it while it does;
    // the database thread started here does the same from then on.
    let started = tracing::dispatcher::with_default(dispatch, || -> anyhow::Result<(AppState, Listening)> {
        #[cfg(feature = "panic-switch")]
        unarr_core::panics::switch::fire(&format!("start:{name}"));
        let opened = open_personality(personality, args, logs)?;
        let state = opened.state;
        // `ReconfigureLogging`: the levels of the files and of the console
        // and the console's format, now and whenever the settings are
        // saved. `RUST_LOG`, when set, is the operator's word on what is
        // logged and stays in force.
        let rust_log = std::env::var_os("RUST_LOG").is_some();
        if rust_log {
            tracing::info!("RUST_LOG is set: it decides what is logged, not the Log Level of the settings");
        }
        state.set_log_level_hook(move |host| control.apply_host(host, rust_log));
        state.apply_log_level();
        // A mock serving every metadata host under `<url>/<host>/`, for
        // replays against `scripts/mock-servarr.py`; unset in real use.
        if let Ok(url) = std::env::var("UNARR_METADATA_UPSTREAM") {
            tracing::warn!(%url, "metadata hosts redirected (UNARR_METADATA_UPSTREAM)");
            state.set_metadata_upstreams(unarr_core::metadata::Upstreams::mock(&url));
        }
        let addr = runtime.block_on(serve(personality, state.clone(), opened.bind, opened.port))?;
        let url_base = state.settings().url_base.clone();
        Ok((state, (name.to_owned(), addr, url_base)))
    });
    match started {
        Ok((state, served)) => Ok((runtime, state, served)),
        Err(e) => {
            // What it had begun (the workers, a listener) ends with its
            // runtime, without waiting for work that may never end.
            runtime.shutdown_background();
            Err(e)
        }
    }
}

/// A personality being served.
struct Running {
    runtime: tokio::runtime::Runtime,
    state: AppState,
}

/// Start what a personality runs: the command runtime and the HTTP server.
async fn serve(
    personality: Personality,
    state: AppState,
    bind: String,
    port: u16,
) -> anyhow::Result<SocketAddr> {
    // The listener comes up first and answers 503 until the command
    // runtime has started, as the originals' `StartingUpMiddleware` does: a
    // proxy in front shows that rather than a refused connection.
    state.set_starting(true);
    // A (host, port) pair resolves names and IPv6 literals such as `::`.
    let listener = tokio::net::TcpListener::bind((bind.as_str(), port))
        .await
        .with_context(|| format!("binding {bind}:{port}"))?;
    let addr = listener.local_addr()?;
    tracing::info!(%addr, ?personality, "listening");
    // Each connection is a task of its own, and a request that panics is
    // answered by the router. The accept loop holds none of Unarr's code
    // and never ends (axum retries a failed accept itself), so it is not
    // started again: should it ever panic, the log says so.
    let app = unarr_api::router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
    unarr_core::panics::spawn_logged("HTTP server", async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!(error = %e, %addr, "The HTTP server stopped");
        }
    });
    state
        .start_runtime()
        .await
        .with_context(|| format!("starting the command runtime for {personality:?}"))?;
    state.set_starting(false);
    // Prowlarr fetches its definitions on start (`ApplicationStartedEvent`).
    if personality == Personality::Prowlarr {
        if let Ok(runtime) = state.commands() {
            let runtime = runtime.clone();
            tokio::spawn(async move { runtime.update_definitions().await });
        }
    }
    // The import read whole tables into memory; the allocator keeps the
    // pages unless told otherwise.
    unarr_core::fs::release_memory();
    // The command runtime's scheduler gives freed pages back on every
    // tick; a personality that runs none yet (Radarr, until it has its
    // commands) would keep what its largest answer needed.
    if state.commands().is_err() {
        unarr_core::panics::supervised("memory release timer", || async {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
            loop {
                tick.tick().await;
                unarr_core::fs::release_idle_memory();
            }
        });
    }
    Ok(addr)
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if let Some(Command::Healthcheck) = args.command {
        std::process::exit(if healthcheck(&args.data) { 0 } else { 1 });
    }
    unarr_core::fs::tune_allocator();
    // A panic unwinds to whoever started the work it happened in.
    unarr_core::panics::install_hook();
    #[cfg(feature = "panic-switch")]
    {
        eprintln!("unarrd: built with the panic switch, for tests only: it panics where asked to");
        // The start of the personalities named here panics.
        for name in std::env::var("UNARR_PANIC_AT_START")
            .unwrap_or_default()
            .split(',')
        {
            if !name.is_empty() {
                unarr_core::panics::switch::arm(&format!("start:{name}"));
            }
        }
    }
    // What is logged outside any personality goes to the console and, through
    // `process_log`, to every personality's recent lines and files.
    let process_log = ProcessLog::new();
    let process_console = console::Console::new(process_console_format(&args.personalities));
    tracing_subscriber::registry()
        .with(log_filter())
        .with(library_log_filter())
        .with(console_layer(&process_console, None))
        .with(process_log.clone())
        .init();

    let personalities: Vec<Personality> = args
        .personalities
        .iter()
        .map(|name| parse_personality(name))
        .collect::<anyhow::Result<_>>()?;
    unarr_core::mediafiles::mediainfo::set_ffprobe_path(args.ffprobe.clone());
    unarr_core::music::fingerprint::set_fpcalc_path(args.fpcalc.clone());
    unarr_core::prowlarr::service::set_default_search_cache(std::time::Duration::from_secs(
        args.search_cache_minutes.saturating_mul(60),
    ));
    unarr_core::prowlarr::service::set_default_solver_concurrency(args.prowlarr_flaresolverr_concurrency);
    for (personality, minutes, count) in [
        (
            Personality::Sonarr,
            args.sonarr_backlog_minutes,
            args.sonarr_backlog_count,
        ),
        (
            Personality::Radarr,
            args.radarr_backlog_minutes,
            args.radarr_backlog_count,
        ),
        (
            Personality::Lidarr,
            args.lidarr_backlog_minutes,
            args.lidarr_backlog_count,
        ),
    ] {
        unarr_core::commands::backlog::set_settings(
            personality,
            unarr_core::commands::backlog::Settings {
                minutes: i64::from(minutes),
                count: count as usize,
            },
        );
        if minutes > 0 && personalities.contains(&personality) {
            tracing::info!(
                app = personality.app_name(),
                minutes,
                count,
                "backlog search on: {count} searches every {minutes} minutes"
            );
        }
    }
    match unarr_core::mediafiles::mediainfo::ffprobe_version() {
        Some(v) => tracing::info!(ffprobe = %v, "media info enabled"),
        None => tracing::warn!(
            path = %unarr_core::mediafiles::mediainfo::ffprobe_path().display(),
            "ffprobe not found; media info and sample detection are off"
        ),
    }
    if !args.import_from.is_empty() {
        check_import_source(&args.import_from, &personalities, &args.data)?;
    }

    // Whatever an earlier run said: nothing listens yet.
    let _ = std::fs::remove_file(args.data.join(LISTENING_FILE));
    let _ = std::fs::remove_file(args.data.join(DOWN_FILE));
    let mut listening: Vec<Listening> = Vec::new();
    let mut running = Vec::new();
    let mut down: Vec<String> = Vec::new();
    for personality in personalities {
        // The log files live with the personality's data, where the
        // originals keep theirs and under their names (`sonarr.txt`).
        let name = personality.app_name().to_lowercase();
        let logs = LogBuffer::for_personality(personality);
        let files = LogFiles::open(&args.data.join(personality_dir(personality)).join("logs"), &name)
            .for_personality(personality);
        process_log.add(logs.clone(), files.clone());
        let (dispatch, mut control) = personality_dispatch(
            &logs,
            &files,
            log_filter(),
            personality_console_format(personality),
        );
        control.process = Some(process_console.clone());
        // A personality that cannot start, by an error or by a panic (a
        // database that does not open, an import or a migration that
        // fails, a port already taken), is reported and left down, and the
        // others start: stopping here would have the container restart in
        // a loop with every one of them down.
        let started =
            unarr_core::panics::catch_sync(|| start(personality, &args, &name, &logs, &dispatch, control))
                .unwrap_or_else(|panic| Err(anyhow::Error::new(panic)));
        match started {
            Ok((runtime, state, served)) => {
                listening.push(served);
                running.push(Running { runtime, state });
            }
            Err(e) => {
                tracing::error!(
                    "{} did not start and is left down until the next start: {e:#}",
                    personality.app_name()
                );
                down.push(name);
            }
        }
    }
    anyhow::ensure!(!running.is_empty(), "no personality could be started");
    if let Err(e) = write_down(&args.data, &down) {
        tracing::warn!(error = %e, "could not record what did not start in {}", args.data.display());
    }
    // For `unarrd healthcheck`: every personality listens. Not being able
    // to say so stops nothing but the health check, which then reports it.
    if let Err(e) = write_listening(&args.data, &listening) {
        tracing::warn!(error = %e, "could not record the listening addresses in {}", args.data.display());
    }
    // Every personality has the lines of the start; no need to keep them.
    process_log.seal();

    // Until a signal, or a shutdown or restart asked through the API.
    let states: Vec<AppState> = running.iter().map(|p| p.state.clone()).collect();
    let asked = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the signal handler")?
        .block_on(async {
            let from_api = futures_first(states.iter().map(|s| s.lifecycle_requested()));
            tokio::select! {
                _ = shutdown_signal() => Lifecycle::Shutdown,
                what = from_api => {
                    // Let the answer to the request leave first.
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    what
                }
            }
        });
    match asked {
        Lifecycle::Shutdown => tracing::info!("shutting down"),
        Lifecycle::Restart => tracing::info!("restarting"),
    }
    // Running commands get a moment to finish: a grab cut between the
    // client and its history row would leave an untracked download. All
    // personalities wait at once, within the 10 s `docker stop` grants.
    let stopping: Vec<_> = running
        .iter()
        .filter_map(|p| {
            let commands = p.state.commands().ok()?.clone();
            let task = p
                .runtime
                .spawn(async move { commands.shutdown(SHUTDOWN_GRACE).await });
            Some((p, task))
        })
        .collect();
    for (personality, task) in stopping {
        let _ = personality.runtime.block_on(task);
    }
    // The listeners and the databases go with the runtimes. Work that
    // ignores the shutdown (a blocking parse) is not waited for: dropping
    // a runtime would wait for it, and the process would not end.
    for personality in running {
        personality
            .runtime
            .shutdown_timeout(std::time::Duration::from_secs(1));
    }
    if asked == Lifecycle::Restart {
        // The same program takes this process's place, with its arguments.
        restart_in_place()?;
    }
    Ok(())
}

/// The first of several futures to finish; never, when there are none.
async fn futures_first<F: std::future::Future>(futures: impl Iterator<Item = F>) -> F::Output {
    let mut all: Vec<std::pin::Pin<Box<F>>> = futures.map(Box::pin).collect();
    std::future::poll_fn(move |cx| {
        for f in all.iter_mut() {
            if let std::task::Poll::Ready(out) = f.as_mut().poll(cx) {
                return std::task::Poll::Ready(out);
            }
        }
        std::task::Poll::Pending
    })
    .await
}

/// `LifecycleService.Restart`: start again as the same program. Where the
/// process cannot be replaced, it exits and whatever supervises it (the
/// container's restart policy) starts it again.
fn restart_in_place() -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let program = std::env::current_exe().context("finding the running program")?;
        let error = std::process::Command::new(program)
            .args(std::env::args_os().skip(1))
            .exec();
        Err(error).context("starting again")
    }
    #[cfg(not(unix))]
    {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The daemon's, for tests that read back what it logged.
    fn personality_dispatch(
        logs: &LogBuffer,
        files: &LogFiles,
        filter: tracing_subscriber::EnvFilter,
        format: unarr_core::config::ConsoleLogFormat,
    ) -> (tracing::Dispatch, LogControl) {
        callsites::never_cache_interest();
        super::personality_dispatch(logs, files, filter, format)
    }

    #[test]
    fn import_source_must_hold_a_database_or_an_import_must_exist() {
        let dir = std::env::temp_dir().join(format!("unarr-import-source-{}", std::process::id()));
        let source = dir.join("source");
        let data = dir.join("data");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let all = [Personality::Sonarr, Personality::Radarr];

        // Nothing anywhere: a typo in the path, most likely.
        let err = check_import_source(std::slice::from_ref(&source), &all, &data)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Sonarr: no sonarr.db"), "{err}");

        // The original database is there for one of the personalities: the
        // other would start blank, so the start stops, naming it.
        std::fs::write(source.join("radarr.db"), b"").unwrap();
        let err = check_import_source(std::slice::from_ref(&source), &all, &data)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Sonarr: no sonarr.db"), "{err}");
        check_import_source(std::slice::from_ref(&source), &[Personality::Radarr], &data).unwrap();

        // A database left by a blank first start is not an import.
        std::fs::remove_file(source.join("radarr.db")).unwrap();
        let own_dir = data.join("sonarr");
        std::fs::create_dir_all(&own_dir).unwrap();
        drop(Db::open(&own_dir.join(Personality::Sonarr.db_file()), Personality::Sonarr).unwrap());
        assert!(check_import_source(std::slice::from_ref(&source), &all, &data).is_err());

        // Once the importer has recorded its source, the personality counts as imported.
        {
            let db = Db::open(&own_dir.join(Personality::Sonarr.db_file()), Personality::Sonarr).unwrap();
            db.call_blocking(|conn| unarr_core::store::config::set_meta(conn, "source.app", "sonarr"))
                .unwrap();
        }
        check_import_source(std::slice::from_ref(&source), &[Personality::Sonarr], &data).unwrap();
        // Sonarr imported does not vouch for a Radarr folder still empty:
        // the start that would bring Radarr up blank and open stops.
        let err = check_import_source(std::slice::from_ref(&source), &all, &data)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Radarr: no radarr.db"), "{err}");
        assert!(check_import_source(std::slice::from_ref(&source), &[Personality::Radarr], &data).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A blank first start writes a config.xml; pointing Unarr at the real
    /// installation afterwards must take the original's settings, not keep
    /// the generated key and the missing login.
    #[test]
    fn generated_config_yields_to_the_imported_one_until_the_import_happened() {
        let dir = std::env::temp_dir().join(format!("unarr-config-{}", std::process::id()));
        let own_dir = dir.join("sonarr");
        std::fs::create_dir_all(&own_dir).unwrap();
        let fixture = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/sonarr"
        ));

        // Blank start: a generated file, random key, no login.
        let generated = load_or_create_config(Personality::Sonarr, &own_dir, None, false).unwrap();
        assert_eq!(generated.authentication_method, AuthenticationMethod::None);
        assert!(own_dir.join("config.xml").is_file());

        // Then --import-from the real installation, nothing imported yet: the original wins.
        let imported = load_or_create_config(Personality::Sonarr, &own_dir, Some(fixture), false).unwrap();
        assert_eq!(imported.api_key, "0123456789abcdef0123456789abcdef");
        assert_eq!(imported.authentication_method, AuthenticationMethod::Forms);

        // After the import, Unarr's own file is authoritative even with the source still around.
        let again = load_or_create_config(Personality::Sonarr, &own_dir, Some(fixture), true).unwrap();
        assert_eq!(again, imported);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The original installation mounted as Unarr's own folder, or an
    /// original the user put there: read in place, byte for byte intact.
    #[test]
    fn an_original_config_in_unarrs_folder_is_never_rewritten() {
        let dir = std::env::temp_dir().join(format!("unarr-config-orig-{}", std::process::id()));
        let own_dir = dir.join("sonarr");
        std::fs::create_dir_all(&own_dir).unwrap();
        let fixture = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/sonarr"
        ));
        let original = std::fs::read(fixture.join("config.xml")).unwrap();
        std::fs::write(own_dir.join("config.xml"), &original).unwrap();

        // Source and destination are the same file.
        let cfg = load_or_create_config(Personality::Sonarr, &own_dir, Some(&own_dir), false).unwrap();
        assert_eq!(cfg.api_key, "0123456789abcdef0123456789abcdef");
        assert_eq!(std::fs::read(own_dir.join("config.xml")).unwrap(), original);
        assert!(!own_dir.join(WRITTEN_BY_UNARR).exists());

        // A file Unarr did not write is kept even when another original is
        // pointed at.
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let mut changed = String::from_utf8(original.clone()).unwrap();
        changed = changed.replace(
            "0123456789abcdef0123456789abcdef",
            "fedcba9876543210fedcba9876543210",
        );
        std::fs::write(other.join("config.xml"), changed).unwrap();
        let cfg = load_or_create_config(Personality::Sonarr, &own_dir, Some(&other), false).unwrap();
        assert_eq!(cfg.api_key, "0123456789abcdef0123456789abcdef");
        assert_eq!(std::fs::read(own_dir.join("config.xml")).unwrap(), original);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Host settings an earlier Unarr kept in the database (issue #141):
    /// with a `config.xml` Unarr wrote, they go into the file once and
    /// leave the database, and a hand edit of the file then takes effect at
    /// the next start; the environment still wins over both.
    #[test]
    fn saved_host_settings_move_into_unarrs_own_config_once() {
        let dir = std::env::temp_dir().join(format!("unarr-config-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let own_dir = dir.join("radarr");
        std::fs::create_dir_all(&own_dir).unwrap();
        let p = Personality::Radarr;
        let (db, mut host) = open_database(p, &own_dir, None).unwrap();
        let path = own_config_file(&own_dir, None).expect("a generated config.xml is Unarr's own");
        assert_eq!(host.log_level, "info");
        db.call_blocking(|conn| {
            unarr_core::store::config::set_meta(
                conn,
                unarr_api::routes::settings_writes::HOST_OVERRIDES,
                r#"{"logLevel":"debug","instanceName":"Radarr 4K"}"#,
            )
        })
        .unwrap();

        take_saved_host_settings(&db, &mut host, Some(&path)).unwrap();
        assert_eq!(host.log_level, "debug");
        assert_eq!(
            meta(&db, unarr_api::routes::settings_writes::HOST_OVERRIDES),
            None
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("<LogLevel>debug</LogLevel>"), "{text}");
        assert!(text.contains("<InstanceName>Radarr 4K</InstanceName>"), "{text}");
        assert_eq!(text.matches("<LogLevel>").count(), 1, "{text}");

        // A hand edit of the file, then a start: the file says.
        std::fs::write(
            &path,
            text.replace("<LogLevel>debug</LogLevel>", "<LogLevel>trace</LogLevel>"),
        )
        .unwrap();
        db.close();
        let (db, mut host) = open_database(p, &own_dir, None).unwrap();
        take_saved_host_settings(&db, &mut host, own_config_file(&own_dir, None).as_deref()).unwrap();
        assert_eq!(host.log_level, "trace");

        // The environment wins, and is never written.
        host.apply_environment(
            p.app_name(),
            [("RADARR__LOG__LEVEL".to_string(), "warn".to_string())],
        );
        assert_eq!(host.log_level, "warn");
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("<LogLevel>trace</LogLevel>"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `config.xml` Unarr did not write, or the original's read in place
    /// with Unarr's marker next to it: never written; what was saved stays
    /// in the database and is laid over it at every start.
    #[test]
    fn saved_host_settings_never_go_into_an_originals_config() {
        let dir = std::env::temp_dir().join(format!("unarr-config-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let own_dir = dir.join("sonarr");
        std::fs::create_dir_all(&own_dir).unwrap();
        let fixture = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/sonarr"
        ));
        let original = std::fs::read(fixture.join("config.xml")).unwrap();
        std::fs::write(own_dir.join("config.xml"), &original).unwrap();
        let p = Personality::Sonarr;

        // No marker.
        assert_eq!(own_config_file(&own_dir, None), None);
        // A marker, but the file is the original read in place.
        std::fs::write(own_dir.join(WRITTEN_BY_UNARR), "").unwrap();
        assert_eq!(own_config_file(&own_dir, Some(&own_dir)), None);
        std::fs::remove_file(own_dir.join(WRITTEN_BY_UNARR)).unwrap();
        // A link to an original, with a marker.
        #[cfg(unix)]
        {
            let linked = dir.join("linked");
            std::fs::create_dir_all(&linked).unwrap();
            std::os::unix::fs::symlink(fixture.join("config.xml"), linked.join("config.xml")).unwrap();
            std::fs::write(linked.join(WRITTEN_BY_UNARR), "").unwrap();
            assert_eq!(own_config_file(&linked, None), None);
        }

        let (db, mut host) = open_database(p, &own_dir, None).unwrap();
        let saved = r#"{"logLevel":"trace"}"#;
        db.call_blocking(move |conn| {
            unarr_core::store::config::set_meta(
                conn,
                unarr_api::routes::settings_writes::HOST_OVERRIDES,
                saved,
            )
        })
        .unwrap();
        take_saved_host_settings(&db, &mut host, own_config_file(&own_dir, None).as_deref()).unwrap();
        assert_eq!(host.log_level, "trace");
        assert_eq!(
            meta(&db, unarr_api::routes::settings_writes::HOST_OVERRIDES).as_deref(),
            Some(saved)
        );
        assert_eq!(std::fs::read(own_dir.join("config.xml")).unwrap(), original);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Each original's folder placed as Unarr's own, as two personalities
    /// in one process are set up: each imports its database once, with its
    /// own importer, and reads its own `config.xml` in place.
    #[test]
    fn two_personalities_import_their_own_installations() {
        let dir = std::env::temp_dir().join(format!("unarr-two-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for p in [Personality::Sonarr, Personality::Radarr] {
            let own_dir = dir.join(personality_dir(p));
            std::fs::create_dir_all(&own_dir).unwrap();
            let fixture = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures"))
                .join(personality_dir(p));
            for file in ["config.xml", p.legacy_db_file()] {
                std::fs::copy(fixture.join(file), own_dir.join(file)).unwrap();
            }
        }
        for (p, port, app, table, rows) in [
            (Personality::Sonarr, 8989, "Sonarr", "series", 38),
            (Personality::Radarr, 7878, "Radarr", "movies", 193),
        ] {
            let own_dir = dir.join(personality_dir(p));
            let legacy = legacy_source(p, &own_dir, &dir, &[]).expect("the original is found in place");
            // Named with --import-from, one folder per original, each
            // personality takes the one that holds its database.
            let both = [dir.join("sonarr"), dir.join("radarr")];
            assert_eq!(legacy_source(p, &own_dir, &dir, &both), Some(own_dir.clone()));
            let (db, host) = open_database(p, &own_dir, Some(&legacy)).unwrap();
            assert_eq!(host.port, port);
            assert_eq!(meta(&db, "source.app").as_deref(), Some(app));
            let count: i64 = db
                .call_blocking(move |conn| {
                    Ok(conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
                })
                .unwrap();
            assert_eq!(count, rows, "{app}");
            db.close();
            // A second start imports nothing again and finds the same rows.
            let (db, _) = open_database(p, &own_dir, Some(&legacy)).unwrap();
            let again: i64 = db
                .call_blocking(move |conn| {
                    Ok(conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
                })
                .unwrap();
            assert_eq!(again, rows, "{app}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `config.xml` from before the user moved into the database holds
    /// the user and its password in clear: with no user in the database,
    /// it becomes the user, under its name in lower case; once there is
    /// one, nothing changes. Recorded on both originals in
    /// `tests/fixtures/*/golden-legacy-user`, with the fixture made by its
    /// `setup.sh`: the login as unarr/fixture worked, `config/host` named
    /// `unarr`, and the elements were gone from `config.xml` after.
    #[test]
    fn the_user_of_an_old_config_xml_becomes_the_user() {
        for p in [Personality::Sonarr, Personality::Radarr] {
            let fixture = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures"))
                .join(personality_dir(p));
            let golden = fixture.join("golden-legacy-user");
            let recorded: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(golden.join("config-host.json")).unwrap())
                    .unwrap();
            assert_eq!(recorded["status"], 200);
            let after = std::fs::read_to_string(golden.join("config-after.xml")).unwrap();
            assert!(
                !after.contains("<Username>") && !after.contains("<Password>"),
                "{after}"
            );

            let dir = std::env::temp_dir().join(format!(
                "unarr-legacy-user-{}-{}",
                p.app_name(),
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let (legacy, own_dir) = (dir.join("original"), dir.join("unarr"));
            std::fs::create_dir_all(&legacy).unwrap();
            std::fs::create_dir_all(&own_dir).unwrap();
            std::fs::copy(fixture.join(p.legacy_db_file()), legacy.join(p.legacy_db_file())).unwrap();
            let xml = std::fs::read_to_string(fixture.join("config.xml")).unwrap();
            // As `setup.sh` leaves it.
            std::fs::write(
                legacy.join("config.xml"),
                xml.replace(
                    "</Config>",
                    "  <Username>Unarr</Username>\n  <Password>fixture</Password>\n</Config>",
                ),
            )
            .unwrap();
            let users = |db: &Db| {
                db.call_blocking(|conn| unarr_core::store::providers::list_users(conn))
                    .unwrap()
            };
            // The fixture has its user: the file's is not taken.
            let (db, host) = open_database(p, &own_dir, Some(&legacy)).unwrap();
            assert_eq!(host.legacy_user, None);
            let before = users(&db);
            assert_eq!(before.len(), 1);
            // An installation with no user yet.
            db.call_blocking(|conn| Ok(conn.execute("DELETE FROM users", [])?))
                .unwrap();
            db.close();
            let _ = std::fs::remove_file(own_dir.join("config.xml"));
            let (db, _) = open_database(p, &own_dir, Some(&legacy)).unwrap();
            let after = users(&db);
            assert_eq!(after.len(), 1);
            assert_eq!(serde_json::json!(after[0].username), recorded["body"]["username"]);
            assert_eq!(after[0].iterations, Some(10_000));
            assert!(unarr_api::ui::verify_password(&after[0], "fixture"));
            assert!(!unarr_api::ui::verify_password(&after[0], "Fixture"));
            // Unarr's own copy of the file does not keep them.
            assert!(!std::fs::read_to_string(own_dir.join("config.xml"))
                .unwrap()
                .contains("Username"));
            db.close();
            // A later start, the original's file read in place, finds a user.
            std::fs::copy(legacy.join("config.xml"), own_dir.join("config.xml")).unwrap();
            let (db, _) = open_database(p, &own_dir, Some(&legacy)).unwrap();
            assert_eq!(users(&db), after);
            db.close();
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    fn meta(db: &Db, key: &'static str) -> Option<String> {
        db.call_blocking(move |conn| unarr_core::store::config::meta(conn, key))
            .unwrap()
    }

    /// A staged backup of Unarr's own replaces the database at the next
    /// start; what was there is kept next to it.
    #[test]
    fn a_staged_unarr_backup_replaces_the_database() {
        let dir = std::env::temp_dir().join(format!("unarr-restore-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let own_dir = dir.join("sonarr");
        let staged = own_dir.join(unarr_core::backup::RESTORE_DIR);
        std::fs::create_dir_all(&staged).unwrap();
        let p = Personality::Sonarr;

        // The backup: a database that says so, and its settings file.
        {
            let db = Db::open(&staged.join(p.db_file()), p).unwrap();
            db.call_blocking(|conn| unarr_core::store::config::set_meta(conn, "test.state", "backup"))
                .unwrap();
            db.call_blocking(|conn| {
                conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
                    .map_err(Into::into)
            })
            .unwrap();
            db.close();
        }
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(with_suffix(&staged.join(p.db_file()), suffix));
        }
        // The installation: a newer database and a generated config.
        let (db, before) = open_database(p, &own_dir, None).unwrap();
        db.call_blocking(|conn| unarr_core::store::config::set_meta(conn, "test.state", "current"))
            .unwrap();
        db.close();
        std::fs::copy(own_dir.join("config.xml"), staged.join("config.xml")).unwrap();
        // The settings changed since the backup was taken.
        let _ = std::fs::remove_file(own_dir.join("config.xml"));
        let changed = load_or_create_config(p, &own_dir, None, false).unwrap();
        assert_ne!(changed.api_key, before.api_key);

        let (db, host) = open_restoring(p, &own_dir, None).unwrap();
        assert_eq!(meta(&db, "test.state").as_deref(), Some("backup"));
        assert_eq!(host.api_key, before.api_key);
        assert!(!staged.exists());
        db.close();
        let kept = Db::open(&before_restore(&own_dir.join(p.db_file())), p).unwrap();
        assert_eq!(meta(&kept, "test.state").as_deref(), Some("current"));
        kept.close();

        // Nothing staged any more: the next start changes nothing.
        let (db, _) = open_restoring(p, &own_dir, None).unwrap();
        assert_eq!(meta(&db, "test.state").as_deref(), Some("backup"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A database file SQLite deleted on close before the rename is not an
    /// error; any other failure to set one aside still is.
    #[test]
    fn a_database_file_gone_before_it_is_set_aside_is_not_an_error() {
        let dir = std::env::temp_dir().join(format!("unarr-set-aside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wal = dir.join("sonarr.db-wal");
        let kept = dir.join("sonarr.db.before-restore-wal");

        // Closed and deleted between `exists()` and the rename.
        set_aside(&wal, &kept).unwrap();
        assert!(!kept.exists());

        // Present: moved.
        std::fs::write(&wal, b"wal").unwrap();
        set_aside(&wal, &kept).unwrap();
        assert!(!wal.exists());
        assert_eq!(std::fs::read(&kept).unwrap(), b"wal");

        // Any other failure still fails: a file onto a non-empty folder.
        let busy = dir.join("busy");
        std::fs::create_dir_all(busy.join("inside")).unwrap();
        std::fs::write(&wal, b"wal").unwrap();
        assert!(set_aside(&wal, &busy).is_err());
        assert!(wal.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A staged backup the original application wrote goes through the
    /// importer; one that cannot be imported leaves everything as it was.
    #[test]
    fn a_staged_original_backup_is_imported_or_abandoned() {
        let dir = std::env::temp_dir().join(format!("unarr-restore-orig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let own_dir = dir.join("sonarr");
        let staged = own_dir.join(unarr_core::backup::RESTORE_DIR);
        std::fs::create_dir_all(&staged).unwrap();
        let p = Personality::Sonarr;
        let fixture = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/sonarr"
        ));

        // A blank installation with its generated key.
        let (db, generated) = open_database(p, &own_dir, None).unwrap();
        db.call_blocking(|conn| unarr_core::store::config::set_meta(conn, "test.state", "current"))
            .unwrap();
        db.close();

        // A broken backup first: not a database at all.
        std::fs::write(staged.join(p.legacy_db_file()), b"not a database").unwrap();
        std::fs::copy(fixture.join("config.xml"), staged.join("config.xml")).unwrap();
        let (db, host) = open_restoring(p, &own_dir, None).unwrap();
        assert_eq!(meta(&db, "test.state").as_deref(), Some("current"));
        assert_eq!(meta(&db, "source.app"), None);
        assert_eq!(host.api_key, generated.api_key);
        assert!(!staged.exists());
        assert!(own_dir.join("restore.failed").is_dir());
        db.close();

        // Then Sonarr's own files, as its backup zip holds them.
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::copy(fixture.join("sonarr.db"), staged.join(p.legacy_db_file())).unwrap();
        std::fs::copy(fixture.join("config.xml"), staged.join("config.xml")).unwrap();
        let (db, host) = open_restoring(p, &own_dir, None).unwrap();
        assert!(meta(&db, "source.app").is_some());
        assert_eq!(meta(&db, "test.state"), None);
        assert_eq!(host.api_key, "0123456789abcdef0123456789abcdef");
        let series: i64 = db
            .call_blocking(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM series", [], |r| r.get(0))?))
            .unwrap();
        assert!(series > 0);
        assert!(!staged.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A listener that answers `GET /tv/ping` with `status` and `body`, and
    /// anything else as the web interface does: 200 and a page.
    fn answering(status: &'static str, body: &'static str) -> SocketAddr {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                // The whole request, however many pieces it comes in.
                let mut request = Vec::new();
                let mut piece = [0u8; 512];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut piece) {
                        Ok(n) if n > 0 => request.extend_from_slice(&piece[..n]),
                        _ => break,
                    }
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let (line, content) = if request.starts_with("GET /tv/ping ") {
                    (status, body)
                } else {
                    ("200 OK", "<!doctype html><title>Sonarr</title>")
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {line}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{content}",
                    content.len()
                );
            }
        });
        addr
    }

    /// Healthy is the ping's own answer and nothing else: not another
    /// status, not the page the web interface serves for a path it does
    /// not know, not silence.
    #[test]
    fn the_ping_is_healthy_only_on_its_own_answer() {
        let wait = std::time::Duration::from_secs(2);
        let up = answering("200 OK", r#"{"status":"OK"}"#);
        ping(up, "/tv", wait).expect("the ping's answer is healthy");
        // The wrong URL base: a 200, and a page.
        let error = ping(up, "", wait).unwrap_err().to_string();
        assert!(error.contains("not the ping's answer"), "{error}");
        let failing = answering("500 Internal Server Error", r#"{"status":"Error"}"#);
        let error = ping(failing, "/tv", wait).unwrap_err().to_string();
        assert!(error.contains("500"), "{error}");
        let lying = answering("200 OK", r#"{"status":"Error"}"#);
        assert!(ping(lying, "/tv", wait).is_err());
        // A port nobody listens on.
        let free = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        assert!(ping(free, "/tv", wait).is_err());
    }

    /// The health check asks the personalities the daemon said it runs,
    /// where it said it listens: nothing before it does, the loopback when
    /// it listens on every address, the URL base it serves under. Its own
    /// arguments name no personality.
    #[test]
    fn the_health_check_asks_what_the_daemon_said() {
        let data = std::env::temp_dir().join(format!("unarr-healthcheck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        assert!(listening(&data).is_err(), "not started yet");
        assert!(!healthcheck(&data));
        let said = |lines: &[(&str, &str, &str)]| {
            let lines: Vec<Listening> = lines
                .iter()
                .map(|(name, addr, base)| (name.to_string(), addr.parse().unwrap(), base.to_string()))
                .collect();
            write_listening(&data, &lines).unwrap();
            listening(&data)
                .unwrap()
                .into_iter()
                .map(|(name, addr, base)| format!("{name} {addr} {base}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            said(&[("radarr", "0.0.0.0:7878", "/movies"), ("lidarr", "[::]:8686", "")]),
            ["radarr 127.0.0.1:7878 /movies", "lidarr [::1]:8686 "]
        );
        assert_eq!(
            said(&[("sonarr", "192.168.250.251:8989", "")]),
            ["sonarr 192.168.250.251:8989 "]
        );
        for bad in ["", "sonarr\n", "sonarr not-an-address /tv\n"] {
            std::fs::write(data.join(LISTENING_FILE), bad).unwrap();
            assert!(listening(&data).is_err(), "{bad:?}");
        }

        // Two personalities, one of them not answering: unhealthy, and
        // healthy once both do.
        let up = answering("200 OK", r#"{"status":"OK"}"#);
        let free = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        write_listening(
            &data,
            &[
                ("sonarr".into(), up, "/tv".into()),
                ("radarr".into(), free, String::new()),
            ],
        )
        .unwrap();
        assert!(!healthcheck(&data));
        write_listening(
            &data,
            &[
                ("sonarr".into(), up, "/tv".into()),
                ("radarr".into(), up, "/tv".into()),
            ],
        )
        .unwrap();
        assert!(healthcheck(&data));

        // The check takes the data directory and nothing else.
        let args = Args::parse_from(["unarrd", "healthcheck", "--data", data.to_str().unwrap()]);
        assert_eq!(args.data, data);
        assert!(Args::try_parse_from(["unarrd", "healthcheck", "--bind", "10.0.0.5"]).is_err());
        assert!(Args::try_parse_from(["unarrd", "healthcheck", "--personalities", "radarr"]).is_err());
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The backlog searches run once a day, one search each, unless set
    /// otherwise; 0 minutes turns one off; a run takes one search at least.
    #[test]
    fn the_backlog_settings_default_to_one_search_a_day() {
        let args = Args::try_parse_from(["unarrd"]).unwrap();
        for (minutes, count) in [
            (args.sonarr_backlog_minutes, args.sonarr_backlog_count),
            (args.radarr_backlog_minutes, args.radarr_backlog_count),
            (args.lidarr_backlog_minutes, args.lidarr_backlog_count),
        ] {
            assert_eq!((minutes, count), (1440, 1));
        }
        let args = Args::try_parse_from(["unarrd", "--lidarr-backlog-minutes", "0"]).unwrap();
        assert_eq!(args.lidarr_backlog_minutes, 0);
        let args = Args::try_parse_from([
            "unarrd",
            "--radarr-backlog-minutes",
            "60",
            "--radarr-backlog-count",
            "3",
        ])
        .unwrap();
        assert_eq!((args.radarr_backlog_minutes, args.radarr_backlog_count), (60, 3));
        assert!(Args::try_parse_from(["unarrd", "--sonarr-backlog-count", "0"]).is_err());
        assert!(Args::try_parse_from(["unarrd", "--lidarr-backlog-minutes", "-5"]).is_err());
    }

    /// A library's `log` records below error (html5ever's "foster
    /// parenting not implemented", on every tracker page) stay out of the
    /// log at any level; its errors and Unarr's own warnings stay in.
    #[test]
    fn library_log_records_below_error_stay_out() {
        let _ = tracing_log::LogTracer::init();
        let dir = std::env::temp_dir().join(format!("unarr-log-libraries-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = LogBuffer::new();
        let files = LogFiles::open(&dir, "prowlarr");
        let (dispatch, control) = personality_dispatch(
            &logs,
            &files,
            "info".into(),
            unarr_core::config::ConsoleLogFormat::Standard,
        );
        tracing::dispatcher::with_default(&dispatch, || {
            control.apply("trace", LogLevel::Info);
            log::warn!(target: "html5ever::tree_builder", "foster parenting not implemented");
            log::info!(target: "rustls::client", "a library at info");
            log::error!(target: "html5ever::tree_builder", "a library error");
            tracing::warn!("our own warning");
        });
        let all = ["prowlarr.txt", "prowlarr.debug.txt", "prowlarr.trace.txt"]
            .iter()
            .map(|n| std::fs::read_to_string(dir.join(n)).unwrap_or_default())
            .collect::<String>();
        assert!(all.contains("our own warning"), "{all}");
        assert!(all.contains("a library error"), "{all}");
        assert!(!all.contains("foster parenting"), "{all}");
        assert!(!all.contains("a library at info"), "{all}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The level of Settings > General changes what a personality logs
    /// while it runs: debug lines of Unarr's own code start to be written,
    /// to the debug file too, and stop again.
    #[test]
    fn the_saved_log_level_takes_effect_at_once() {
        let dir = std::env::temp_dir().join(format!("unarr-log-level-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = LogBuffer::new();
        let files = LogFiles::open(&dir, "sonarr");
        let (dispatch, control) = personality_dispatch(
            &logs,
            &files,
            "info".into(),
            unarr_core::config::ConsoleLogFormat::Standard,
        );
        let apply = |level: &str| control.apply(level, LogLevel::Info);
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        tracing::dispatcher::with_default(&dispatch, || {
            apply("info");
            tracing::debug!("quiet at info");
            apply("debug");
            tracing::debug!("heard at debug");
            tracing::trace!("quiet at debug");
            // A library's debug lines stay out at any level.
            tracing::debug!(target: "hyper::client", "a library at debug");
            apply("trace");
            tracing::trace!("heard at trace");
            apply("info");
            tracing::debug!("quiet again");
            tracing::info!("always there");
        });
        let (info, debug, trace) = (
            read("sonarr.txt"),
            read("sonarr.debug.txt"),
            read("sonarr.trace.txt"),
        );
        assert!(
            info.contains("always there") && !info.contains("heard at debug"),
            "{info}"
        );
        // The debug file takes debug and worse; the trace file, written
        // from the moment the level was trace, everything.
        assert!(
            debug.contains("heard at debug") && !debug.contains("heard at trace"),
            "{debug}"
        );
        assert!(
            trace.contains("heard at trace") && !trace.contains("heard at debug"),
            "{trace}"
        );
        for file in [&info, &debug, &trace] {
            for never in [
                "quiet at info",
                "quiet at debug",
                "a library at debug",
                "quiet again",
            ] {
                assert!(!file.contains(never), "'{never}' in:\n{file}");
            }
        }
        // Back at info the debug file takes nothing more.
        assert!(!debug.contains("always there"), "{debug}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The console has a level of its own (`ConsoleLogLevel`): a louder
    /// console lets nothing more into the files or the recent lines, a
    /// quieter one takes nothing from them.
    #[test]
    fn the_console_level_leaves_the_files_and_recent_lines_alone() {
        let dir = std::env::temp_dir().join(format!("unarr-console-level-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = LogBuffer::new();
        let files = LogFiles::open(&dir, "sonarr");
        let (dispatch, control) = personality_dispatch(
            &logs,
            &files,
            "info".into(),
            unarr_core::config::ConsoleLogFormat::Standard,
        );
        tracing::dispatcher::with_default(&dispatch, || {
            control.apply("info", LogLevel::Trace);
            tracing::debug!("for the console only");
            tracing::info!("everywhere at info");
            control.apply("debug", LogLevel::Warn);
            tracing::debug!("for the files at debug");
        });
        let recent: Vec<String> = logs.entries().into_iter().map(|e| e.message).collect();
        assert!(recent.contains(&"everywhere at info".to_string()), "{recent:?}");
        assert!(
            recent.contains(&"for the files at debug".to_string()),
            "{recent:?}"
        );
        assert!(
            !recent.contains(&"for the console only".to_string()),
            "{recent:?}"
        );
        let info = std::fs::read_to_string(dir.join("sonarr.txt")).unwrap_or_default();
        let debug = std::fs::read_to_string(dir.join("sonarr.debug.txt")).unwrap_or_default();
        assert!(info.contains("everywhere at info"), "{info}");
        assert!(
            debug.contains("for the files at debug") && !debug.contains("for the console only"),
            "{debug}"
        );
        assert_eq!(
            combined_filter("info", LogLevel::Trace).to_string(),
            settings_filter("trace").to_string()
        );
        assert_eq!(
            combined_filter("debug", LogLevel::Warn).to_string(),
            settings_filter("debug").to_string()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `ConsoleLogFormat` set only in `config.xml` reaches the lines logged
    /// outside any personality as well, once a personality has read it.
    #[test]
    fn the_settings_format_reaches_the_process_console() {
        let dir = std::env::temp_dir().join(format!("unarr-process-console-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = LogBuffer::new();
        let files = LogFiles::open(&dir, "sonarr");
        let (_, mut control) = personality_dispatch(
            &logs,
            &files,
            "info".into(),
            unarr_core::config::ConsoleLogFormat::Standard,
        );
        let process = console::Console::new(unarr_core::config::ConsoleLogFormat::Standard);
        control.process = Some(process.clone());
        let mut host = unarr_import::config_xml::parse(
            "<Config><ApiKey>k</ApiKey><ConsoleLogFormat>Clef</ConsoleLogFormat></Config>",
            8989,
        )
        .unwrap();
        for rust_log in [false, true] {
            control.apply_host(&host, rust_log);
            assert_eq!(process.format(), unarr_core::config::ConsoleLogFormat::Clef);
            host.console_log_format = unarr_core::config::ConsoleLogFormat::Standard;
            control.apply_host(&host, rust_log);
            assert_eq!(process.format(), unarr_core::config::ConsoleLogFormat::Standard);
            host.console_log_format = unarr_core::config::ConsoleLogFormat::Clef;
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Each personality's console starts in the format of its own
    /// `<APP>__LOG__CONSOLEFORMAT`; the lines outside any personality take
    /// the first one set.
    #[test]
    fn a_console_starts_in_its_own_personalitys_format() {
        use unarr_core::config::ConsoleLogFormat;
        let only_radarr = |name: &str| (name == "RADARR__LOG__CONSOLEFORMAT").then(|| "Clef".to_string());
        assert_eq!(env_console_format(Personality::Sonarr, only_radarr), None);
        assert_eq!(
            env_console_format(Personality::Radarr, only_radarr),
            Some(ConsoleLogFormat::Clef)
        );
        let both = ["sonarr".to_string(), "radarr".to_string()];
        assert_eq!(
            process_console_format_with(&both, only_radarr),
            ConsoleLogFormat::Clef
        );
        assert_eq!(
            process_console_format_with(&both[..1], only_radarr),
            ConsoleLogFormat::Standard
        );
        // `Enum.TryParse` with regard to case: `clef` is no format.
        let lower = |name: &str| (name == "SONARR__LOG__CONSOLEFORMAT").then(|| "clef".to_string());
        assert_eq!(env_console_format(Personality::Sonarr, lower), None);
    }

    /// One process, two personalities: whatever a personality's threads
    /// log (its tasks, the tasks they spawn, blocking work, its database
    /// thread) lands in its own files and recent lines, and nowhere else.
    #[test]
    fn each_personality_logs_to_its_own_files() {
        let root = std::env::temp_dir().join(format!("unarr-personality-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let start = |name: &'static str| {
            let logs = LogBuffer::new();
            let files = LogFiles::open(&root.join(name).join("logs"), name);
            // Not the environment's level: the test asserts on info lines
            // whatever `RUST_LOG` the shell exports.
            let (dispatch, _) = personality_dispatch(
                &logs,
                &files,
                "info".into(),
                unarr_core::config::ConsoleLogFormat::Standard,
            );
            let runtime = personality_runtime(name, &dispatch).unwrap();
            // As `main` does: opened, and its database started, as itself.
            let db = tracing::dispatcher::with_default(&dispatch, || {
                tracing::info!("{name} opening");
                Db::open_in_memory().unwrap()
            });
            (logs, dispatch, runtime, db)
        };
        let sonarr = start("sonarr");
        let radarr = start("radarr");
        // Interleaved, so that neither merely happens to be the last set.
        for (name, (_, dispatch, runtime, db)) in
            [("sonarr", &sonarr), ("radarr", &radarr), ("sonarr", &sonarr)]
        {
            let db = db.clone();
            tracing::dispatcher::with_default(dispatch, || {
                runtime.block_on(async move {
                    tokio::spawn(async move {
                        tracing::info!("{name} from a task");
                        tokio::spawn(async move { tracing::info!("{name} from a task of a task") })
                            .await
                            .unwrap();
                        tokio::task::spawn_blocking(move || tracing::warn!("{name} from blocking work"))
                            .await
                            .unwrap();
                        db.call(move |_| {
                            tracing::info!("{name} from the database thread");
                            Ok(())
                        })
                        .await
                        .unwrap();
                    })
                    .await
                    .unwrap();
                });
            });
        }
        // A thread of neither logs to neither.
        tracing::info!("sonarr radarr from the process");

        let wrote = [
            "opening",
            "from a task",
            "from a task of a task",
            "from blocking work",
            "from the database thread",
        ];
        for (name, other, (logs, ..)) in [("sonarr", "radarr", &sonarr), ("radarr", "sonarr", &radarr)] {
            let file =
                std::fs::read_to_string(root.join(name).join("logs").join(format!("{name}.txt"))).unwrap();
            let recent: Vec<String> = logs.entries().into_iter().map(|e| e.message).collect();
            for what in wrote {
                let line = format!("{name} {what}");
                assert!(file.contains(&line), "{name}.txt lacks '{line}':\n{file}");
                assert!(recent.contains(&line), "{name}'s recent lines lack '{line}'");
            }
            assert!(
                !file.contains(other),
                "{name}.txt holds a line of {other}:\n{file}"
            );
            assert!(recent.iter().all(|m| !m.contains(other)));
        }
        drop((sonarr, radarr));
        let _ = std::fs::remove_dir_all(&root);
    }
}
