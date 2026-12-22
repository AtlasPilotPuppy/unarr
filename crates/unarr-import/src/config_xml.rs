//! Parser for the original applications' `config.xml`.
//!
//! The file is a flat `<Config>` element whose children are the settings
//! Sonarr/Radarr/Lidarr persist outside the database: the HTTP listener, the
//! API key, authentication, logging, the URL base and the instance name.
//! Anything missing takes the same default the original would apply, so a
//! half-written file (Sonarr fills in elements lazily) imports cleanly.

use std::path::Path;

use anyhow::Context;
pub use unarr_core::config::{
    AuthenticationMethod, AuthenticationRequired, ConsoleLogFormat, HostConfig, LegacyUser,
};

/// Parse the text of a `config.xml`. `default_port` is the personality's
/// port, used when `<Port>` is absent.
pub fn parse(xml: &str, default_port: u16) -> anyhow::Result<HostConfig> {
    let doc = roxmltree::Document::parse(xml).context("config.xml is not well-formed XML")?;
    let root = doc.root_element();
    anyhow::ensure!(
        root.has_tag_name("Config"),
        "config.xml root element is <{}>, expected <Config>",
        root.tag_name().name()
    );

    let text = |name: &str| -> Option<String> {
        root.children()
            .find(|n| n.is_element() && n.has_tag_name(name))
            .map(|n| n.text().unwrap_or("").trim().to_string())
    };
    let string = |name: &str, default: &str| text(name).unwrap_or_else(|| default.to_string());
    let boolean = |name: &str, default: bool| -> anyhow::Result<bool> {
        match text(name) {
            None => Ok(default),
            Some(v) => match v.to_ascii_lowercase().as_str() {
                "true" => Ok(true),
                "false" => Ok(false),
                "" => Ok(default),
                other => anyhow::bail!("<{name}> is {other:?}, expected True or False"),
            },
        }
    };
    let port = |name: &str, default: u16| -> anyhow::Result<u16> {
        match text(name) {
            None => Ok(default),
            Some(v) if v.is_empty() => Ok(default),
            Some(v) => v
                .parse()
                .with_context(|| format!("<{name}> is {v:?}, expected a port")),
        }
    };

    let api_key = text("ApiKey").filter(|k| !k.is_empty());
    anyhow::ensure!(api_key.is_some(), "config.xml has no <ApiKey>");

    Ok(HostConfig {
        bind_address: string("BindAddress", "*"),
        port: port("Port", default_port)?,
        ssl_port: port("SslPort", 9898)?,
        enable_ssl: boolean("EnableSsl", false)?,
        launch_browser: boolean("LaunchBrowser", true)?,
        api_key: api_key.unwrap_or_default(),
        authentication_method: match text("AuthenticationMethod") {
            // Radarr 7's OIDC sign-in is not supported yet (#30): refuse to
            // start, and say what to do.
            Some(v) if v.trim().eq_ignore_ascii_case("oidc") => anyhow::bail!(
                "AuthenticationMethod {v:?} (OIDC sign-in) is not supported yet; \
                 set <AuthenticationMethod> in config.xml to Forms, Basic, External or None"
            ),
            Some(v) if !v.is_empty() => AuthenticationMethod::parse(&v)
                .ok_or_else(|| anyhow::anyhow!("unknown AuthenticationMethod {v:?}"))?,
            // Sonarr v4 defaults to Forms; older files simply have no element.
            _ => AuthenticationMethod::Forms,
        },
        authentication_required: match text("AuthenticationRequired") {
            Some(v) if !v.is_empty() => AuthenticationRequired::parse(&v)
                .ok_or_else(|| anyhow::anyhow!("unknown AuthenticationRequired {v:?}"))?,
            _ => AuthenticationRequired::Enabled,
        },
        allowed_hosts: string("AllowedHosts", ""),
        trusted_networks: string("TrustedNetworks", ""),
        branch: string("Branch", "main"),
        log_level: string("LogLevel", "info"),
        ssl_cert_path: string("SslCertPath", ""),
        ssl_cert_password: string("SslCertPassword", ""),
        ssl_key_path: string("SslKeyPath", ""),
        oidc: unarr_core::config::OidcSettings {
            authority: string("OidcAuthority", ""),
            client_id: string("OidcClientId", ""),
            client_secret: string("OidcClientSecret", ""),
            user_identifier: string("OidcUserIdentifier", ""),
            scopes: string("OidcScopes", "openid profile email"),
        },
        url_base: string("UrlBase", ""),
        instance_name: text("InstanceName").filter(|s| !s.is_empty()),
        analytics_enabled: boolean("AnalyticsEnabled", true)?,
        theme: string("Theme", "auto"),
        trust_cgnat_ip_addresses: boolean("TrustCgnatIpAddresses", false)?,
        console_log_level: string("ConsoleLogLevel", ""),
        console_log_format: match text("ConsoleLogFormat") {
            Some(v) if !v.is_empty() => ConsoleLogFormat::parse(&v, true)
                .ok_or_else(|| anyhow::anyhow!("unknown ConsoleLogFormat {v:?}"))?,
            _ => ConsoleLogFormat::Standard,
        },
        // `UserService.Handle(ApplicationStartedEvent)`: both elements, or
        // nothing; their text as it is, the password in clear.
        legacy_user: {
            let raw = |name: &str| {
                root.children()
                    .find(|n| n.is_element() && n.has_tag_name(name))
                    .map(|n| n.text().unwrap_or("").to_string())
            };
            match (raw("Username"), raw("Password")) {
                (Some(username), Some(password)) => Some(LegacyUser { username, password }),
                _ => None,
            }
        },
    })
}

/// Read and parse `config.xml` from `path`.
pub fn read(path: &Path, default_port: u16) -> anyhow::Result<HostConfig> {
    let xml = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    parse(&xml, default_port)
}

/// Render a `config.xml` in the originals' format, for installations that
/// have none to import.
pub fn render(cfg: &HostConfig) -> String {
    let method = method_name(cfg.authentication_method);
    let required = required_name(cfg.authentication_required);
    format!(
        "<Config>\n  <BindAddress>{}</BindAddress>\n  <Port>{}</Port>\n  <SslPort>{}</SslPort>\n  <EnableSsl>{}</EnableSsl>\n  <LaunchBrowser>{}</LaunchBrowser>\n  <ApiKey>{}</ApiKey>\n  <AuthenticationMethod>{}</AuthenticationMethod>\n  <AuthenticationRequired>{}</AuthenticationRequired>\n  <Branch>{}</Branch>\n  <LogLevel>{}</LogLevel>\n  <SslCertPath>{}</SslCertPath>\n  <SslCertPassword>{}</SslCertPassword>\n  <UrlBase>{}</UrlBase>\n  <InstanceName>{}</InstanceName>\n  <AllowedHosts>{}</AllowedHosts>\n  <TrustedNetworks>{}</TrustedNetworks>\n  <AnalyticsEnabled>{}</AnalyticsEnabled>\n  <Theme>{}</Theme>\n{}</Config>\n",
        escape(&cfg.bind_address),
        cfg.port,
        cfg.ssl_port,
        bool_name(cfg.enable_ssl),
        bool_name(cfg.launch_browser),
        escape(&cfg.api_key),
        method,
        required,
        escape(&cfg.branch),
        escape(&cfg.log_level),
        escape(&cfg.ssl_cert_path),
        escape(&cfg.ssl_cert_password),
        escape(&cfg.url_base),
        escape(cfg.instance_name.as_deref().unwrap_or("")),
        escape(&cfg.allowed_hosts),
        escape(&cfg.trusted_networks),
        bool_name(cfg.analytics_enabled),
        escape(&cfg.theme),
        console_elements(cfg, &escape),
    )
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn bool_name(b: bool) -> &'static str {
    if b {
        "True"
    } else {
        "False"
    }
}

fn method_name(m: AuthenticationMethod) -> &'static str {
    match m {
        AuthenticationMethod::None => "None",
        AuthenticationMethod::Basic => "Basic",
        AuthenticationMethod::Forms => "Forms",
        AuthenticationMethod::External => "External",
    }
}

fn required_name(r: AuthenticationRequired) -> &'static str {
    match r {
        AuthenticationRequired::Enabled => "Enabled",
        AuthenticationRequired::DisabledForLocalAddresses => "DisabledForLocalAddresses",
        AuthenticationRequired::DisabledForLocalhost => "DisabledForLocalhost",
    }
}

/// The `config.xml` elements, with their text, of the host settings named
/// by their API names (`logLevel`, `port`...), as `cfg` holds them: what
/// `ConfigFileProvider.SaveConfigDictionary` writes. A name with no
/// element is left out.
pub fn elements<'a>(cfg: &HostConfig, keys: impl IntoIterator<Item = &'a str>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for key in keys {
        let text = match key {
            "bindAddress" => cfg.bind_address.clone(),
            "port" => cfg.port.to_string(),
            "sslPort" => cfg.ssl_port.to_string(),
            "enableSsl" => bool_name(cfg.enable_ssl).into(),
            "launchBrowser" => bool_name(cfg.launch_browser).into(),
            "apiKey" => cfg.api_key.clone(),
            "authenticationMethod" => method_name(cfg.authentication_method).into(),
            "authenticationRequired" => required_name(cfg.authentication_required).into(),
            "allowedHosts" => cfg.allowed_hosts.clone(),
            "trustedNetworks" => cfg.trusted_networks.clone(),
            "branch" => cfg.branch.clone(),
            "logLevel" => cfg.log_level.clone(),
            "consoleLogLevel" => cfg.console_log_level.clone(),
            "sslCertPath" => cfg.ssl_cert_path.clone(),
            "sslCertPassword" => cfg.ssl_cert_password.clone(),
            "sslKeyPath" => cfg.ssl_key_path.clone(),
            "oidcAuthority" => cfg.oidc.authority.clone(),
            "oidcClientId" => cfg.oidc.client_id.clone(),
            "oidcClientSecret" => cfg.oidc.client_secret.clone(),
            "oidcUserIdentifier" => cfg.oidc.user_identifier.clone(),
            "oidcScopes" => cfg.oidc.scopes.clone(),
            "urlBase" => cfg.url_base.clone(),
            "instanceName" => cfg.instance_name.clone().unwrap_or_default(),
            "analyticsEnabled" => bool_name(cfg.analytics_enabled).into(),
            "theme" => cfg.theme.clone(),
            "trustCgnatIpAddresses" => bool_name(cfg.trust_cgnat_ip_addresses).into(),
            _ => continue,
        };
        let mut name = key.to_string();
        name[..1].make_ascii_uppercase();
        out.push((name, text));
    }
    out
}

/// The text of a `config.xml` with `values` (element, text) set, as
/// `ConfigFileProvider.SetValue` sets them: an element already holding
/// the text is left as it is, one holding another text is replaced in
/// place, a missing one is added at the end of `<Config>`. Every other
/// byte of the file, its other elements and their order, is kept. `None`
/// when nothing changes.
pub fn update(xml: &str, values: &[(String, String)]) -> anyhow::Result<Option<String>> {
    let doc = roxmltree::Document::parse(xml).context("config.xml is not well-formed XML")?;
    let root = doc.root_element();
    anyhow::ensure!(
        root.has_tag_name("Config"),
        "config.xml root element is <{}>, expected <Config>",
        root.tag_name().name()
    );
    let root_range = root.range();
    anyhow::ensure!(
        !xml[root_range.clone()].ends_with("/>"),
        "config.xml has an empty <Config/>"
    );
    // Where the closing tag starts, and the indentation of a new line
    // before it when the tag is alone on its line.
    let close = xml[..root_range.end]
        .rfind("</")
        .context("config.xml has no closing </Config>")?;
    let line_start = xml[..close].rfind('\n').map_or(0, |i| i + 1);
    let alone = xml[line_start..close].trim().is_empty();
    let indent = root
        .children()
        .find(|n| n.is_element())
        .map(|n| {
            let start = n.range().start;
            let from = xml[..start].rfind('\n').map_or(start, |i| i + 1);
            xml[from..start].to_string()
        })
        .filter(|i| i.trim().is_empty())
        .unwrap_or_else(|| "  ".to_string());

    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let mut added = String::new();
    for (name, text) in values {
        let element = format!("<{name}>{}</{name}>", escape(text));
        match root
            .children()
            .find(|n| n.is_element() && n.has_tag_name(name.as_str()))
        {
            Some(node) if node.text().unwrap_or("").trim() == text.trim() => {}
            Some(node) => edits.push((node.range(), element)),
            None if alone => added.push_str(&format!("{indent}{element}\n")),
            None => added.push_str(&element),
        }
    }
    if edits.is_empty() && added.is_empty() {
        return Ok(None);
    }
    if !added.is_empty() {
        let at = if alone { line_start } else { close };
        edits.push((at..at, added));
    }
    edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
    let mut out = xml.to_string();
    for (range, text) in edits {
        out.replace_range(range, &text);
    }
    // A text XML cannot hold (a control character) would leave a file the
    // next start cannot read: the save fails instead, as `XDocument.Save`
    // throws in the originals, and the file is left as it was.
    roxmltree::Document::parse(&out).context("the settings saved cannot be written in config.xml")?;
    Ok(Some(out))
}

/// Set `values` in the `config.xml` at `path` (see [`update`]). The new
/// text goes to a temporary file in the same folder, given the file's
/// mode and owner, then renamed over it: a crash leaves the old file or
/// the new one, never half of one. Whether the file changed.
pub fn update_file(path: &Path, values: &[(String, String)]) -> anyhow::Result<bool> {
    use std::io::Write;
    // One save at a time: two would each read the file the other replaces.
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let xml = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let Some(text) = update(&xml, values).with_context(|| format!("updating {}", path.display()))? else {
        return Ok(false);
    };
    let metadata = std::fs::metadata(path)?;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // One name: a file a crash left behind is replaced, not kept.
    let tmp = dir.join(format!(".{name}.tmp"));
    let written = (|| -> anyhow::Result<()> {
        let _ = std::fs::remove_file(&tmp);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        // Readable by no one else until it has the file's own mode: the
        // file holds the API key.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        file.write_all(text.as_bytes())?;
        std::fs::set_permissions(&tmp, metadata.permissions())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mine = file.metadata()?;
            if (mine.uid(), mine.gid()) != (metadata.uid(), metadata.gid()) {
                // Unarr may write a file it does not own (a group-writable
                // one): the originals write in place and succeed, so the
                // save goes on, the file now Unarr's.
                if let Err(e) = std::os::unix::fs::chown(&tmp, Some(metadata.uid()), Some(metadata.gid())) {
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "could not keep the owner of config.xml; it is now owned by the user Unarr runs as"
                    );
                }
            }
        }
        file.sync_all()?;
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written?;
    // The rename itself, on disk.
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(true)
}

/// `ConsoleLogLevel` and `ConsoleLogFormat`, which the originals do not
/// write until they are set (`persist: false`). The legacy user is never
/// written: the originals drop elements they do not know at start.
fn console_elements(cfg: &HostConfig, escape: &dyn Fn(&str) -> String) -> String {
    let mut out = String::new();
    if !cfg.console_log_level.is_empty() {
        out.push_str(&format!(
            "  <ConsoleLogLevel>{}</ConsoleLogLevel>\n",
            escape(&cfg.console_log_level)
        ));
    }
    if cfg.console_log_format != ConsoleLogFormat::Standard {
        out.push_str(&format!(
            "  <ConsoleLogFormat>{}</ConsoleLogFormat>\n",
            cfg.console_log_format.name()
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/sonarr/config.xml"
    );

    #[test]
    fn parses_the_fixture() {
        let cfg = read(Path::new(FIXTURE), 8989).unwrap();
        assert_eq!(cfg.port, 8989);
        assert_eq!(cfg.ssl_port, 9898);
        assert!(!cfg.enable_ssl);
        assert!(cfg.launch_browser);
        assert_eq!(cfg.api_key, "0123456789abcdef0123456789abcdef");
        assert_eq!(cfg.authentication_method, AuthenticationMethod::Forms);
        assert_eq!(cfg.authentication_required, AuthenticationRequired::Enabled);
        assert_eq!(cfg.branch, "main");
        assert_eq!(cfg.log_level, "debug");
        assert_eq!(cfg.url_base, "");
        assert_eq!(cfg.instance_name.as_deref(), Some("Sonarr"));
        assert_eq!(
            cfg.effective_instance_name(unarr_core::Personality::Sonarr),
            "Sonarr"
        );
        assert_eq!(cfg.allowed_hosts, "*");
        assert_eq!(cfg.trusted_networks, "");
        // The anonymised fixture comes from an installation with telemetry off.
        assert!(!cfg.analytics_enabled);
    }

    #[test]
    fn missing_elements_take_defaults() {
        let cfg = parse("<Config><ApiKey>k</ApiKey></Config>", 7878).unwrap();
        assert_eq!(cfg.port, 7878);
        assert_eq!(cfg.bind_address, "*");
        assert!(cfg.launch_browser);
        assert_eq!(cfg.authentication_method, AuthenticationMethod::Forms);
        assert_eq!(cfg.instance_name, None);
        assert_eq!(
            cfg.effective_instance_name(unarr_core::Personality::Radarr),
            "Radarr"
        );
    }

    #[test]
    fn honours_instance_names_that_keep_the_app_name() {
        let cfg = parse(
            "<Config><ApiKey>k</ApiKey><InstanceName>Sonarr 4K</InstanceName><UrlBase>/sonarr/</UrlBase></Config>",
            8989,
        )
        .unwrap();
        assert_eq!(
            cfg.effective_instance_name(unarr_core::Personality::Sonarr),
            "Sonarr 4K"
        );
        assert_eq!(cfg.normalized_url_base(), "/sonarr");
    }

    #[test]
    fn an_oidc_sign_in_stops_the_start_and_says_what_to_do() {
        let err = parse(
            "<Config><ApiKey>k</ApiKey><AuthenticationMethod>Oidc</AuthenticationMethod></Config>",
            7878,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("not supported yet"), "{err}");
        assert!(err.contains("Forms"), "{err}");
        let err = parse(
            "<Config><ApiKey>k</ApiKey><AuthenticationMethod>Ldap</AuthenticationMethod></Config>",
            7878,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("unknown AuthenticationMethod"), "{err}");
    }

    #[test]
    fn rejects_files_without_an_api_key() {
        assert!(parse("<Config><Port>1</Port></Config>", 8989).is_err());
        assert!(parse("<Nope/>", 8989).is_err());
        assert!(parse("not xml", 8989).is_err());
    }

    #[test]
    fn render_round_trips() {
        let cfg = read(Path::new(FIXTURE), 8989).unwrap();
        let again = parse(&render(&cfg), 8989).unwrap();
        assert_eq!(again, cfg);
        let mut console = cfg.clone();
        console.console_log_level = "warn".into();
        console.console_log_format = ConsoleLogFormat::Clef;
        let text = render(&console);
        assert!(text.contains("<ConsoleLogLevel>warn</ConsoleLogLevel>"), "{text}");
        assert_eq!(parse(&text, 8989).unwrap(), console);
        // Unset, as the originals leave them, they are not written.
        assert!(!render(&cfg).contains("ConsoleLog"));
    }

    /// The console's level and format, as the originals read them: the
    /// level as it is written, the format without regard to case.
    #[test]
    fn reads_the_console_settings() {
        let cfg = parse(
            "<Config><ApiKey>k</ApiKey><ConsoleLogLevel>Warn</ConsoleLogLevel><ConsoleLogFormat>clef</ConsoleLogFormat></Config>",
            8989,
        )
        .unwrap();
        assert_eq!(cfg.console_log_level, "Warn");
        assert_eq!(cfg.console_log_format, ConsoleLogFormat::Clef);
        let cfg = parse("<Config><ApiKey>k</ApiKey></Config>", 8989).unwrap();
        assert_eq!(
            (cfg.console_log_level.as_str(), cfg.console_log_format),
            ("", ConsoleLogFormat::Standard)
        );
        assert!(parse(
            "<Config><ApiKey>k</ApiKey><ConsoleLogFormat>Json</ConsoleLogFormat></Config>",
            8989
        )
        .is_err());
    }

    /// A file from before Sonarr v3: the user and the password in clear,
    /// both or nothing, and never written back.
    #[test]
    fn reads_the_user_of_a_file_from_before_v3() {
        let cfg = parse(
            "<Config><ApiKey>k</ApiKey><Username>Unarr</Username><Password> fixture </Password></Config>",
            8989,
        )
        .unwrap();
        assert_eq!(
            cfg.legacy_user,
            Some(LegacyUser {
                username: "Unarr".into(),
                password: " fixture ".into()
            })
        );
        assert!(!render(&cfg).contains("Username") && !render(&cfg).contains("fixture"));
        let half = parse(
            "<Config><ApiKey>k</ApiKey><Username>Unarr</Username></Config>",
            8989,
        )
        .unwrap();
        assert_eq!(half.legacy_user, None);
        assert_eq!(read(Path::new(FIXTURE), 8989).unwrap().legacy_user, None);
    }

    fn set(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(n, t)| (n.to_string(), t.to_string()))
            .collect()
    }

    #[test]
    fn an_update_keeps_every_other_byte_and_adds_what_is_missing() {
        let xml = "<Config>\n  <Port>7878</Port>\n  <Unknown>kept</Unknown>\n  <LogLevel>info</LogLevel>\n  <ApiKey>k</ApiKey>\n</Config>\n";
        let out = update(
            xml,
            &set(&[("LogLevel", "debug"), ("InstanceName", "A & B"), ("Port", "7878")]),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            out,
            "<Config>\n  <Port>7878</Port>\n  <Unknown>kept</Unknown>\n  <LogLevel>debug</LogLevel>\n  <ApiKey>k</ApiKey>\n  <InstanceName>A &amp; B</InstanceName>\n</Config>\n"
        );
        assert_eq!(parse(&out, 7878).unwrap().instance_name.as_deref(), Some("A & B"));
        // Nothing to change: no new text.
        assert_eq!(update(&out, &set(&[("LogLevel", "debug")])).unwrap(), None);
        // A file on one line, an empty element.
        let out = update(
            "<Config><ApiKey>k</ApiKey><UrlBase /></Config>",
            &set(&[("UrlBase", "/r"), ("Theme", "dark")]),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            out,
            "<Config><ApiKey>k</ApiKey><UrlBase>/r</UrlBase><Theme>dark</Theme></Config>"
        );
        assert!(update("<Settings/>", &set(&[("Port", "1")])).is_err());
        // A control character XML cannot hold: refused, not written.
        let err = update(xml, &set(&[("InstanceName", "A\u{1}")])).unwrap_err();
        assert!(format!("{err:#}").contains("cannot be written"), "{err:#}");
    }

    #[test]
    fn the_elements_are_those_the_originals_write() {
        let mut cfg = parse("<Config><ApiKey>k</ApiKey></Config>", 7878).unwrap();
        cfg.enable_ssl = true;
        cfg.authentication_required = AuthenticationRequired::DisabledForLocalAddresses;
        let got = elements(
            &cfg,
            [
                "port",
                "enableSsl",
                "authenticationRequired",
                "instanceName",
                "nothing",
            ],
        );
        assert_eq!(
            got,
            set(&[
                ("Port", "7878"),
                ("EnableSsl", "True"),
                ("AuthenticationRequired", "DisabledForLocalAddresses"),
                ("InstanceName", ""),
            ])
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_updated_keeps_its_mode_and_leaves_no_temporary_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("unarr-config-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.xml");
        std::fs::write(
            &path,
            "<Config>\n  <ApiKey>k</ApiKey>\n  <LogLevel>info</LogLevel>\n</Config>\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        // What a crash left behind is replaced.
        std::fs::write(dir.join(".config.xml.tmp"), "left").unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(update_file(&path, &set(&[("LogLevel", "a\u{1}")])).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(update_file(&path, &set(&[("LogLevel", "debug")])).unwrap());
        assert!(!update_file(&path, &set(&[("LogLevel", "debug")])).unwrap());
        assert_eq!(read(&path, 7878).unwrap().log_level, "debug");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, vec![std::ffi::OsString::from("config.xml")]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
