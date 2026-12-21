//! The settings validators of Prowlarr's indexer classes
//! (`*SettingsValidator`), as the writes, `testall`, the search and the
//! applications' sync ask them (`indexer.Settings.Validate()`).
//!
//! Each class's settings derive from one of the original's bases, whose
//! validator runs first: `NoAuthSettingsValidator` (the common limits and
//! the torrent seeding, warnings), `UserPassBaseSettingsValidator` (a
//! user name and a password), `CookieBaseSettingsValidator` (a cookie);
//! Newznab, Torznab, Headphones, TorrentPotato, Torrent RSS and NZBIndex
//! have validators of their own. Failures are named as FluentValidation
//! names them (`BaseSettings.QueryLimit`) and worded as the original.

use chrono::{NaiveDate, Utc};
use serde_json::{json, Value};

use crate::model::Provider;
use crate::validation::ValidationFailure;

/// `IndexerBaseSettings.MinQueryTimeout` and `MaxQueryTimeout`.
const MIN_QUERY_TIMEOUT: i64 = 10;
const MAX_QUERY_TIMEOUT: i64 = 300;

/// The base a class's settings derive from, which decides its validator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Base {
    /// `NoAuthTorrentBaseSettings`.
    NoAuth,
    /// `UserPassTorrentBaseSettings`.
    UserPass,
    /// `CookieTorrentBaseSettings`.
    Cookie,
    /// `GazelleUserPassOrCookieSettings`.
    UserPassOrCookie,
    /// A validator of its own (Newznab, Torznab...).
    Own,
}

/// The base of each class Unarr runs, and the rules its own validator
/// adds: `(field, property, rule)`.
fn class(implementation: &str) -> (Base, &'static [(&'static str, &'static str, Rule)]) {
    use Rule::*;
    match implementation {
        // NoAuth and its own rules.
        "AnimeBytes" => (
            Base::NoAuth,
            &[
                ("username", "Username", NotEmpty),
                ("passkey", "Passkey", AnimeBytesPasskey),
            ],
        ),
        "AvistaZ" | "AnimeZ" | "CinemaZ" | "ExoticaZ" | "PrivateHD" => (
            Base::NoAuth,
            &[
                ("username", "Username", NotEmpty),
                ("password", "Password", NotEmpty),
                ("pid", "Pid", NotEmpty),
            ],
        ),
        "BeyondHD" => (
            Base::NoAuth,
            &[
                ("apiKey", "ApiKey", NotEmptyLength(32)),
                ("rssKey", "RssKey", NotEmptyLength(32)),
            ],
        ),
        "BroadcastheNet" => (Base::NoAuth, &[("apiKey", "ApiKey", NotEmpty)]),
        "Cardigann" => (Base::NoAuth, &[("definitionFile", "DefinitionFile", NotEmpty)]),
        "FileList" => (
            Base::NoAuth,
            &[
                ("username", "Username", NotEmpty),
                ("passkey", "Passkey", NotEmpty),
            ],
        ),
        "GazelleGames" => (Base::NoAuth, &[("apikey", "Apikey", NotEmpty)]),
        "HDBits" => (
            Base::NoAuth,
            &[("username", "Username", NotEmpty), ("apiKey", "ApiKey", NotEmpty)],
        ),
        "MTeamTp" => (Base::NoAuth, &[("apiKey", "ApiKey", NotEmpty)]),
        "MyAnonamouse" => (Base::NoAuth, &[("mamId", "MamId", NotEmpty)]),
        "Orpheus" => (Base::NoAuth, &[("apikey", "Apikey", NotEmpty)]),
        "PassThePopcorn" => (
            Base::NoAuth,
            &[("aPIUser", "APIUser", NotEmpty), ("aPIKey", "APIKey", NotEmpty)],
        ),
        "Redacted" => (Base::NoAuth, &[("apikey", "Apikey", NotEmpty)]),
        "SceneHD" => (Base::NoAuth, &[("passkey", "Passkey", NotEmptyLength(32))]),
        "SpeedApp" | "RetroFlix" => (
            Base::NoAuth,
            &[("email", "Email", NotEmpty), ("password", "Password", NotEmpty)],
        ),
        "TorrentSyndikat" => (Base::NoAuth, &[("apiKey", "ApiKey", NotEmpty)]),
        "Anidex" | "Knaben" | "Nebulance" | "SubsPlease" | "TorrentsCSV" => (Base::NoAuth, &[]),
        // UserPass and its own rules.
        "Shazbat" => (
            Base::UserPass,
            &[("showPagesFetchLimit", "ShowPagesFetchLimit", ShowPages)],
        ),
        "PreToMe" => (Base::UserPass, &[("pin", "Pin", NotEmpty)]),
        "Anidub" | "BakaBT" | "HDTorrents" | "ImmortalSeed" | "Libble" | "NorBits" | "RevolutionTT"
        | "RuTracker" | "SpeedCD" | "Toloka" | "TorrentBytes" | "Uniotaku" | "XSpeeds" | "AlphaRatio"
        | "BrokenStones" | "DesiGaane" | "SecretCinema" => (Base::UserPass, &[]),
        "DICMusic" | "GreatPosterWall" => (Base::UserPassOrCookie, &[]),
        // Cookie and its own rules.
        "IPTorrents" | "PixelHD" => (Base::Cookie, &[("userAgent", "UserAgent", NotEmpty)]),
        "BitHDTV" | "TorrentDay" => (Base::Cookie, &[]),
        _ => (Base::Own, &[]),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    NotEmpty,
    /// `NotEmpty().Length(n)`.
    NotEmptyLength(usize),
    /// AnimeBytes': 32, 48 or 56 characters.
    AnimeBytesPasskey,
    /// Shazbat's: from 1 to 5 when set.
    ShowPages,
}

fn text<'a>(settings: &'a Value, field: &str) -> &'a str {
    settings[field].as_str().unwrap_or("")
}

/// A rule `AsWarning()`: it keeps the attempted value and says it is a
/// warning in its state.
fn warning(property: &str, message: &str, value: Value) -> ValidationFailure {
    let mut f = ValidationFailure::setting(property, message, value);
    f.is_warning = true;
    f
}

fn not_empty(property: &str, value: &Value) -> ValidationFailure {
    ValidationFailure::setting_not_empty(property, value.clone())
}

fn rule(settings: &Value, field: &str, property: &str, r: Rule, out: &mut Vec<ValidationFailure>) {
    let value = &settings[field];
    let s = text(settings, field);
    match r {
        Rule::NotEmpty => {
            if s.trim().is_empty() {
                out.push(not_empty(property, value));
            }
        }
        Rule::NotEmptyLength(n) => {
            if s.trim().is_empty() {
                out.push(not_empty(property, value));
            }
            let len = s.chars().count();
            if len != n {
                out.push(ValidationFailure::setting(
                    property,
                    &format!(
                        "'{}' must be {n} characters in length. You entered {len} characters.",
                        crate::validation::display_name(property)
                    ),
                    value.clone(),
                ));
            }
        }
        Rule::AnimeBytesPasskey => {
            if s.trim().is_empty() {
                out.push(not_empty(property, value));
            }
            if !matches!(s.chars().count(), 32 | 48 | 56) {
                out.push(ValidationFailure::setting(
                    property,
                    "Passkey length must be 32, 48 or 56",
                    value.clone(),
                ));
            }
        }
        Rule::ShowPages => {
            if let Some(n) = value.as_i64() {
                if n <= 0 {
                    out.push(ValidationFailure::setting(
                        property,
                        "Should be greater than zero",
                        json!(n),
                    ));
                }
                if n > 5 {
                    out.push(ValidationFailure::setting(
                        property,
                        "Should be less than or equal to 5",
                        json!(n),
                    ));
                }
            }
        }
    }
}

/// `IndexerCommonSettingsValidator`, on `BaseSettings`.
fn common(settings: &Value, out: &mut Vec<ValidationFailure>) {
    let base = &settings["baseSettings"];
    for (key, property) in [
        ("queryLimit", "BaseSettings.QueryLimit"),
        ("grabLimit", "BaseSettings.GrabLimit"),
    ] {
        let value = &base[key];
        if value.as_i64().is_some_and(|v| v <= 0) {
            out.push(ValidationFailure::setting(
                property,
                "Should be greater than zero",
                value.clone(),
            ));
        }
    }
    let timeout = &base["queryTimeout"];
    if let Some(t) = timeout.as_i64() {
        if !(MIN_QUERY_TIMEOUT..=MAX_QUERY_TIMEOUT).contains(&t) {
            out.push(ValidationFailure::setting(
                "BaseSettings.QueryTimeout",
                &format!("Should be between {MIN_QUERY_TIMEOUT} and {MAX_QUERY_TIMEOUT} seconds"),
                timeout.clone(),
            ));
        }
    }
}

/// `IndexerTorrentSettingsValidator`, on `TorrentBaseSettings`: warnings.
fn torrent(settings: &Value, out: &mut Vec<ValidationFailure>) {
    let t = &settings["torrentBaseSettings"];
    for (key, property) in [
        ("appMinimumSeeders", "TorrentBaseSettings.AppMinimumSeeders"),
        ("seedRatio", "TorrentBaseSettings.SeedRatio"),
        ("seedTime", "TorrentBaseSettings.SeedTime"),
        ("packSeedTime", "TorrentBaseSettings.PackSeedTime"),
    ] {
        let value = &t[key];
        if value.as_f64().is_some_and(|v| v <= 0.0) {
            out.push(warning(property, "Should be greater than zero", value.clone()));
        }
    }
}

/// `ValidRootUrl`: not empty, a URL that starts with http.
fn root_url(settings: &Value, out: &mut Vec<ValidationFailure>) {
    let url = text(settings, "baseUrl");
    let value = &settings["baseUrl"];
    if url.trim().is_empty() {
        out.push(not_empty("BaseUrl", value));
    }
    let valid = !url.is_empty()
        && !url.starts_with(' ')
        && !url.ends_with(' ')
        && url.to_ascii_lowercase().starts_with("http")
        && reqwest::Url::parse(url).is_ok_and(|u| u.host_str().is_some());
    if !valid {
        out.push(ValidationFailure::setting(
            "BaseUrl",
            "must be valid URL that starts with http(s)://",
            value.clone(),
        ));
    }
}

/// `NewznabSettingsValidator` and `TorznabSettingsValidator`.
fn nab(settings: &Value, torznab: bool, now: chrono::DateTime<Utc>, out: &mut Vec<ValidationFailure>) {
    common(settings, out);
    if torznab {
        torrent(settings, out);
    }
    root_url(settings, out);
    let api_path = settings["apiPath"].as_str().unwrap_or("/api");
    let lower = api_path.trim_start_matches('/').to_ascii_lowercase();
    let absolute = ["http://", "https://"].iter().any(|scheme| {
        lower.strip_prefix(scheme).is_some_and(|rest| {
            rest.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        })
    });
    if absolute {
        out.push(ValidationFailure::setting(
            "ApiPath",
            "Must be a valid URL path (ie: '/api')",
            settings["apiPath"].clone(),
        ));
    }
    const API_KEY_ALLOW_LIST: [&str; 7] = [
        "nzbs.org",
        "nzb.life",
        "dognzb.cr",
        "nzbplanet.net",
        "nzbid.org",
        "nzbndx.com",
        "nzbindex.in",
    ];
    let base = text(settings, "baseUrl").to_lowercase();
    if !torznab
        && API_KEY_ALLOW_LIST.iter().any(|h| base.contains(h))
        && text(settings, "apiKey").trim().is_empty()
    {
        out.push(not_empty("ApiKey", &settings["apiKey"]));
    }
    let extra = text(settings, "additionalParameters");
    if !extra.trim().is_empty() && !additional_parameters_ok(extra) {
        out.push(ValidationFailure::setting(
            "AdditionalParameters",
            "'Additional Parameters' is not in the correct format.",
            json!(extra),
        ));
    }
    let vip = text(settings, "vipExpiration");
    if !torznab && !vip.trim().is_empty() {
        let date = parse_date(vip);
        if date.is_none() {
            out.push(ValidationFailure::setting(
                "VipExpiration",
                "Correctly formatted date is required",
                json!(vip),
            ));
        }
        // `IsFutureDate` fails on a date it cannot read as well.
        if date.is_none_or(|d| d <= now.date_naive()) {
            out.push(warning("VipExpiration", "Must be a future date", json!(vip)));
        }
    }
}

/// `(&.+?\=.+?)+` found in the text.
fn additional_parameters_ok(s: &str) -> bool {
    s.match_indices('&').any(|(i, _)| {
        s[i + 1..]
            .find('=')
            .is_some_and(|eq| eq > 0 && i + 1 + eq + 1 < s.len())
    })
}

/// `DateTime.TryParse` of the dates the UI asks for (`yyyy-mm-dd`).
pub(crate) fn parse_date(s: &str) -> Option<NaiveDate> {
    let s = s.trim();
    [
        "%Y-%m-%d",
        "%Y/%m/%d",
        "%m/%d/%Y",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
    ]
    .iter()
    .find_map(|f| {
        NaiveDate::parse_from_str(s, f)
            .ok()
            .or_else(|| chrono::NaiveDateTime::parse_from_str(s, f).ok().map(|d| d.date()))
    })
}

/// The failures of an indexer's settings, in the original's order.
pub fn validate_at(p: &Provider, now: chrono::DateTime<Utc>) -> Vec<ValidationFailure> {
    validate_settings(&p.implementation, &p.settings, now)
}

/// [`validate_at`] of an implementation's settings.
pub fn validate_settings(
    implementation: &str,
    s: &Value,
    now: chrono::DateTime<Utc>,
) -> Vec<ValidationFailure> {
    let mut out = Vec::new();
    match implementation {
        "Newznab" => nab(s, false, now, &mut out),
        "Torznab" => nab(s, true, now, &mut out),
        "Headphones" => {
            rule(s, "username", "Username", Rule::NotEmpty, &mut out);
            rule(s, "password", "Password", Rule::NotEmpty, &mut out);
            common(s, &mut out);
        }
        "TorrentPotato" => {
            rule(s, "user", "User", Rule::NotEmpty, &mut out);
            rule(s, "passkey", "Passkey", Rule::NotEmpty, &mut out);
            root_url(s, &mut out);
            common(s, &mut out);
            torrent(s, &mut out);
        }
        "TorrentRssIndexer" => {
            root_url(s, &mut out);
            common(s, &mut out);
            torrent(s, &mut out);
        }
        // `NzbIndexSettingsValidator` has no rule.
        "NzbIndex" => {}
        other => {
            let (base, own) = class(other);
            if base != Base::Own {
                common(s, &mut out);
                torrent(s, &mut out);
            }
            match base {
                Base::UserPass => {
                    rule(s, "username", "Username", Rule::NotEmpty, &mut out);
                    rule(s, "password", "Password", Rule::NotEmpty, &mut out);
                }
                Base::Cookie => rule(s, "cookie", "Cookie", Rule::NotEmpty, &mut out),
                Base::UserPassOrCookie => {
                    let (user, password, cookie) = (
                        text(s, "username").trim().is_empty(),
                        text(s, "password").trim().is_empty(),
                        text(s, "cookie").trim().is_empty(),
                    );
                    if cookie && user {
                        out.push(not_empty("Username", &s["username"]));
                    }
                    if cookie && password {
                        out.push(not_empty("Password", &s["password"]));
                    }
                    if user && password && cookie {
                        out.push(not_empty("Cookie", &s["cookie"]));
                    }
                }
                Base::NoAuth | Base::Own => {}
            }
            for (field, property, r) in own {
                rule(s, field, property, *r, &mut out);
            }
        }
    }
    out
}

/// [`validate_at`] now.
pub fn validate(p: &Provider) -> Vec<ValidationFailure> {
    validate_at(p, Utc::now())
}

/// `Settings.Validate().IsValid`: no error, warnings allowed.
pub fn settings_valid(p: &Provider) -> bool {
    validate(p).iter().all(|f| f.is_warning)
}

/// The same for an implementation's settings.
pub fn valid_settings(implementation: &str, settings: &Value) -> bool {
    validate_settings(implementation, settings, Utc::now())
        .iter()
        .all(|f| f.is_warning)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ProviderKind;

    fn indexer(implementation: &str, settings: Value) -> Provider {
        Provider {
            kind: ProviderKind::Indexer,
            id: 1,
            name: "i".into(),
            implementation: implementation.into(),
            config_contract: format!("{implementation}Settings"),
            settings,
            tags: Vec::new(),
            attributes: json!({}),
        }
    }

    fn names(failures: &[ValidationFailure]) -> Vec<(&str, bool)> {
        failures
            .iter()
            .map(|f| (f.property_name.as_str(), f.is_warning))
            .collect()
    }

    #[test]
    fn the_bases_run_before_the_class_rules() {
        let p = indexer(
            "Shazbat",
            json!({"username": "", "password": "x", "showPagesFetchLimit": 6, "baseSettings": {"queryLimit": 0}, "torrentBaseSettings": {"seedRatio": 0}}),
        );
        assert_eq!(
            names(&validate(&p)),
            [
                ("BaseSettings.QueryLimit", false),
                ("TorrentBaseSettings.SeedRatio", true),
                ("Username", false),
                ("ShowPagesFetchLimit", false),
            ]
        );
        assert!(!settings_valid(&p));
    }

    #[test]
    fn warnings_leave_the_settings_valid() {
        let p = indexer("Knaben", json!({"torrentBaseSettings": {"seedTime": 0}}));
        assert_eq!(names(&validate(&p)), [("TorrentBaseSettings.SeedTime", true)]);
        assert!(settings_valid(&p));
    }

    #[test]
    fn lengths_and_either_credentials() {
        let p = indexer("BeyondHD", json!({"apiKey": "x".repeat(32), "rssKey": "short"}));
        let failures = validate(&p);
        assert_eq!(failures.len(), 1);
        assert_eq!(
            failures[0].error_message,
            "'Rss Key' must be 32 characters in length. You entered 5 characters."
        );
        assert!(validate(&indexer("DICMusic", json!({"cookie": "c=1"}))).is_empty());
        assert_eq!(
            names(&validate(&indexer("DICMusic", json!({})))),
            [("Username", false), ("Password", false), ("Cookie", false)]
        );
    }

    #[test]
    fn newznab_as_prowlarr_checks_it() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-03T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let p = indexer(
            "Newznab",
            json!({"baseUrl": "https://api.nzbplanet.net", "apiPath": "/api", "apiKey": "", "vipExpiration": "2026-01-01", "additionalParameters": "nope"}),
        );
        assert_eq!(
            names(&validate_at(&p, now)),
            [
                ("ApiKey", false),
                ("AdditionalParameters", false),
                ("VipExpiration", true)
            ]
        );
        let ok = indexer(
            "Newznab",
            json!({"baseUrl": "https://x.example", "additionalParameters": "&a=b"}),
        );
        assert!(validate_at(&ok, now).is_empty());
    }
}
