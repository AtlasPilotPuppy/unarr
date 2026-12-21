//! The indexer resources of Prowlarr's read endpoints: `GET /api/v1/indexer`,
//! `GET /api/v1/indexer/{id}` and `GET /api/v1/indexer/schema`, built as
//! `IndexerFactory` and `IndexerResourceMapper` build them.
//!
//! A Cardigann indexer is built from its YAML definition
//! ([`super::definitions`]). The other implementations are compiled C# in
//! the original; what their schema entries say is kept as data
//! (`definitions/prowlarr-native-schema.json`, recorded from the original),
//! and a stored one is that entry with the row's values, except Newznab and
//! Torznab, whose URL and capabilities come from the stored settings.

use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};

use super::caps::Capabilities;
use super::definitions::{CardigannDefinition, Definitions, SettingsField};
use crate::collation;

/// The schema entries of the implementations other than Cardigann, as the
/// original answers them (`GetDefaultDefinitions`, presets included),
/// ordered by implementation name.
const NATIVE_SCHEMA: &str = include_str!("../../definitions/prowlarr-native-schema.json");

/// The fields of `CardigannSettings` (`SchemaBuilder.ToSchema`), which
/// precede a definition's own settings.
const CARDIGANN_FIELDS: &str = r#"[
 {"advanced": false, "hidden": "hidden", "isFloat": false, "name": "definitionFile", "order": 0, "privacy": "normal", "type": "textbox"},
 {"advanced": false, "helpText": "Select which base url Prowlarr will use for requests to the site", "isFloat": false, "label": "Base Url", "name": "baseUrl", "order": 1, "privacy": "normal", "selectOptionsProviderAction": "getUrls", "type": "select"},
 {"advanced": true, "helpText": "The number of max queries as specified by the respective unit that Prowlarr will allow to the site", "isFloat": false, "label": "Query Limit", "name": "baseSettings.queryLimit", "order": 2, "privacy": "normal", "type": "number"},
 {"advanced": true, "helpText": "The number of max grabs as specified by the respective unit that Prowlarr will allow to the site", "isFloat": false, "label": "Grab Limit", "name": "baseSettings.grabLimit", "order": 3, "privacy": "normal", "type": "number"},
 {"advanced": true, "helpText": "The unit of time for counting limits per indexer", "isFloat": false, "label": "Limits Unit", "name": "baseSettings.limitsUnit", "order": 4, "privacy": "normal", "selectOptions": [{"hint": "(0)", "name": "Day", "order": 0, "value": 0}, {"hint": "(1)", "name": "Hour", "order": 1, "value": 1}], "type": "select", "value": 0},
 {"advanced": true, "helpText": "How long to wait for a response from this indexer before giving up. Leave empty to use the default (100 seconds)", "isFloat": false, "label": "Query Timeout", "name": "baseSettings.queryTimeout", "order": 5, "privacy": "normal", "type": "number", "unit": "seconds"},
 {"advanced": true, "helpText": "Minimum seeders required by the Applications for the indexer to grab, empty is Sync profile's default", "isFloat": false, "label": "Apps Minimum Seeders", "name": "torrentBaseSettings.appMinimumSeeders", "order": 6, "privacy": "normal", "type": "number"},
 {"advanced": false, "helpText": "The ratio a torrent should reach before stopping, empty uses the download client's default. Ratio should be at least 1.0 and follow the indexers rules", "isFloat": true, "label": "Seed Ratio", "name": "torrentBaseSettings.seedRatio", "order": 7, "privacy": "normal", "type": "number"},
 {"advanced": true, "helpText": "The time a torrent should be seeded before stopping, empty uses the download client's default", "isFloat": false, "label": "Seed Time", "name": "torrentBaseSettings.seedTime", "order": 8, "privacy": "normal", "type": "number", "unit": "minutes"},
 {"advanced": true, "helpText": "The time a pack (season or discography) torrent should be seeded before stopping, empty is app's default", "isFloat": false, "label": "Pack Seed Time", "name": "torrentBaseSettings.packSeedTime", "order": 9, "privacy": "normal", "type": "number", "unit": "minutes"},
 {"advanced": true, "helpText": "When enabled, this indexer will prefer the use of magnet URLs for grabs with fallback to torrent links", "isFloat": false, "label": "Prefer Magnet URL", "name": "torrentBaseSettings.preferMagnetUrl", "order": 10, "privacy": "normal", "type": "checkbox", "value": false}
]"#;

const CARDIGANN: &str = "Cardigann";
const PRIVATE_VALUE: &str = "********";

/// A row of the `Indexers` table.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexerRow {
    pub id: i32,
    pub name: String,
    pub implementation: String,
    /// The `Settings` column, parsed (`Value::Null` when empty).
    pub settings: Value,
    pub config_contract: String,
    pub enable: bool,
    pub priority: i32,
    pub added: DateTime<Utc>,
    pub redirect: bool,
    pub app_profile_id: i32,
    pub tags: Vec<i32>,
    pub download_client_id: i32,
}

/// `GET /api/v1/indexer/schema`: every implementation's template, ordered
/// by implementation name, the Cardigann ones sorted by definition file
/// (the original gives them in the order its folder lists them). Each
/// definition is parsed, built and dropped in turn.
pub fn schema(defs: &Definitions) -> Vec<Value> {
    let native = native_entries();
    let cut = native
        .iter()
        .position(|e| collation::compare(str_of(e, "implementationName"), CARDIGANN).is_gt())
        .unwrap_or(native.len());
    let mut out = Vec::with_capacity(native.len() + 600);
    let mut native = native.into_iter();
    out.extend(native.by_ref().take(cut));
    defs.all(|def| match cardigann_template(&def) {
        Ok(entry) => out.push(entry),
        Err(err) => tracing::warn!("Prowlarr definition {}: {err}", def.file),
    });
    out.extend(native);
    out
}

/// `GET /api/v1/indexer/{id}`: the resource of a stored indexer, or `None`
/// where the original answers a not-found: a Cardigann indexer whose
/// definition is missing or cannot be mapped (`IndexerFactory.Get`), or an
/// implementation Unarr does not know.
pub fn resource(defs: &Definitions, row: &IndexerRow) -> Option<Value> {
    Builder::new(defs).build(row, true)
}

/// `GET /api/v1/indexer`: the resources of the stored indexers, ordered by
/// name. A Cardigann indexer whose definition cannot be mapped is kept with
/// what was mapped before the failure, as `IndexerFactory.All` keeps it; an
/// implementation Unarr does not know is left out (the original removes
/// those rows when it starts).
pub fn resources(defs: &Definitions, rows: &[IndexerRow]) -> Vec<Value> {
    let builder = Builder::new(defs);
    let mut out: Vec<Value> = rows.iter().filter_map(|row| builder.build(row, false)).collect();
    out.sort_by(|a, b| collation::compare(str_of(a, "name"), str_of(b, "name")));
    out
}

/// .NET's `Encoding.EncodingName` for the encodings definitions name
/// (`Encoding.GetEncoding`, with the code pages provider registered).
pub fn encoding_name(name: &str) -> Option<&'static str> {
    let name = name.trim().to_ascii_lowercase();
    Some(match name.as_str() {
        "utf-8" | "utf8" | "unicode-1-1-utf-8" | "unicode-2-0-utf-8" | "x-unicode20utf8" => "Unicode (UTF-8)",
        "iso-8859-1" | "latin1" | "l1" | "iso_8859-1" | "iso8859-1" | "cp819" | "ibm819" | "csisolatin1" => {
            "Western European (ISO)"
        }
        "iso-8859-2" | "latin2" | "l2" | "iso_8859-2" | "iso8859-2" | "csisolatin2" => {
            "Central European (ISO)"
        }
        "iso-8859-5" | "cyrillic" | "iso_8859-5" | "csisolatincyrillic" => "Cyrillic (ISO)",
        "koi8-r" | "koi" | "koi8" | "koi8r" | "cskoi8r" => "Cyrillic (KOI8-R)",
        "koi8-u" | "koi8-ru" => "Cyrillic (KOI8-U)",
        "windows-874" | "tis-620" | "dos-874" | "iso-8859-11" => "Thai (Windows)",
        "windows-1250" | "x-cp1250" => "Central European (Windows)",
        "windows-1251" | "x-cp1251" => "Cyrillic (Windows)",
        "windows-1252" | "x-ansi" => "Western European (Windows)",
        "windows-1253" => "Greek (Windows)",
        "windows-1254" => "Turkish (Windows)",
        "windows-1255" => "Hebrew (Windows)",
        "windows-1256" | "cp1256" => "Arabic (Windows)",
        "windows-1257" => "Baltic (Windows)",
        "windows-1258" => "Vietnamese (Windows)",
        "gb2312" | "gbk" | "cp936" | "csgb2312" => "Chinese Simplified (GB2312)",
        "big5" | "cn-big5" | "csbig5" | "x-x-big5" => "Chinese Traditional (Big5)",
        "shift_jis" | "shift-jis" | "sjis" | "csshiftjis" | "ms_kanji" | "x-sjis" => "Japanese (Shift-JIS)",
        "euc-kr" | "ks_c_5601-1987" | "cseuckr" => "Korean",
        "us-ascii" | "ascii" => "US-ASCII",
        _ => return None,
    })
}

/// `NormalizeTitle`: the resource's `sortName`.
pub fn normalize_title(title: &str) -> String {
    static RE: OnceLock<[fancy_regex::Regex; 5]> = OnceLock::new();
    let re = RE.get_or_init(|| {
        [
            fancy_regex::Regex::new(r"(\s|\.|,|_|-|=|'|\|)+").expect("regex"),
            fancy_regex::Regex::new(r"[^\w\s]").expect("regex"),
            fancy_regex::Regex::new(r"(?i)\b(a|an|the|and|or|of)\b\s?").expect("regex"),
            fancy_regex::Regex::new(r"\s{2,}").expect("regex"),
            fancy_regex::Regex::new(r"(\&|\:|\\|\/)+").expect("regex"),
        ]
    });
    let t = re[0].replace_all(title, " ");
    let t = re[1].replace_all(&t, "");
    let t = re[2].replace_all(&t, "");
    let t = re[3].replace_all(&t, " ");
    let t = re[4].replace_all(&t, "");
    t.trim().to_lowercase()
}

/// The classes the original marks obsolete: it cannot add them, but they
/// are still its types, so an indexer of one stays.
const OBSOLETE_CLASSES: [&str; 13] = [
    "Animedia",
    "BinSearch",
    "CGPeers",
    "FunFile",
    "HDSpace",
    "HDTorrents",
    "PornoLab",
    "Rarbg",
    "SceneTime",
    "SecretCinema",
    "Shizaproject",
    "Xthor",
    "ZonaQ",
];

/// Whether an indexer's implementation is one of the original's classes
/// (`ProviderFactory.RemoveMissingImplementations` keeps it): Cardigann,
/// a class of the recorded schema, or an obsolete one.
pub fn is_known_implementation(implementation: &str) -> bool {
    implementation.eq_ignore_ascii_case("Cardigann")
        || OBSOLETE_CLASSES
            .iter()
            .any(|c| c.eq_ignore_ascii_case(implementation))
        || native_entries()
            .iter()
            .any(|e| str_of(e, "implementation").eq_ignore_ascii_case(implementation))
}

// ---------------------------------------------------------------------------

fn native_entries() -> Vec<Value> {
    match serde_json::from_str::<Value>(NATIVE_SCHEMA) {
        Ok(Value::Array(entries)) => entries,
        _ => Vec::new(),
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn cardigann_fields() -> Vec<Value> {
    match serde_json::from_str::<Value>(CARDIGANN_FIELDS) {
        Ok(Value::Array(fields)) => fields,
        _ => Vec::new(),
    }
}

fn info_link(name: &str) -> String {
    format!(
        "https://wiki.servarr.com/prowlarr/supported-indexers#{}",
        name.to_lowercase().replace(' ', "-")
    )
}

fn privacy_of(kind: Option<&str>) -> &'static str {
    match kind {
        Some("private") => "private",
        Some("public") => "public",
        _ => "semiPrivate",
    }
}

fn urls(links: &Option<Vec<Option<String>>>) -> Option<Value> {
    links.as_ref().map(|l| {
        Value::Array(
            l.iter()
                .map(|u| u.clone().map_or(Value::Null, Value::String))
                .collect(),
        )
    })
}

fn opt_str(v: &Option<String>) -> Value {
    v.clone().map_or(Value::Null, Value::String)
}

/// Remove the keys whose value is null, as the original's serializer
/// leaves them out.
fn without_nulls(mut entry: Map<String, Value>) -> Value {
    entry.retain(|_, v| !v.is_null());
    Value::Object(entry)
}

// ---------------------------------------------------------------------------
// Cardigann.

/// `MapCardigannField`: a definition's setting as a field of the resource.
fn cardigann_field(indexer_name: &str, setting: &SettingsField, order: usize) -> Value {
    let kind = setting.kind.as_deref();
    let mut field = Map::new();
    field.insert("order".into(), json!(order));
    field.insert("name".into(), opt_str(&setting.name));
    field.insert("label".into(), opt_str(&setting.label));
    field.insert(
        "type".into(),
        match kind {
            Some("text") => json!("textbox"),
            other => other.map_or(Value::Null, |t| json!(t)),
        },
    );
    field.insert("advanced".into(), json!(false));
    field.insert("privacy".into(), json!("normal"));
    field.insert("isFloat".into(), json!(false));
    let value = match kind {
        Some("select") => {
            let mut options: Vec<&(String, Option<String>)> = setting.options.iter().flatten().collect();
            options.sort_by(|a, b| collation::compare(&a.0, &b.0));
            field.insert(
                "selectOptions".into(),
                Value::Array(
                    options
                        .iter()
                        .enumerate()
                        .map(|(i, (_, name))| {
                            let mut o = Map::new();
                            o.insert("value".into(), json!(i));
                            o.insert("name".into(), opt_str(name));
                            o.insert("order".into(), json!(0));
                            without_nulls(o)
                        })
                        .collect(),
                ),
            );
            let index = setting
                .default
                .as_ref()
                .and_then(|d| options.iter().position(|(k, _)| k == d));
            json!(index.map_or(-1, |i| i as i64))
        }
        Some("checkbox") => json!(setting
            .default
            .as_deref()
            .is_some_and(|d| d.trim().eq_ignore_ascii_case("true"))),
        Some(info @ ("info_cookie" | "info_flaresolverr" | "info_useragent" | "info_category_8000")) => {
            field.insert("type".into(), json!("info"));
            let (label, value, link) = match info {
                "info_cookie" => (
                    "How to get the Cookie".to_string(),
                    "<ol><li>Login to this tracker with your browser</li><li>If present in the login page, ensure you have the <b>Remember me</b> ticked and the <b>Log Me Out if IP Changes</b> unticked when you login</li><li>Navigate to the web site's torrent search page to view the list of available torrents for download</li><li>Open the <b>DevTools</b> panel by pressing <b>F12</b></li><li>Select the <b>Network</b> tab</li><li>Click on the <b>Doc</b> button (Chrome Browser) or <b>HTML</b> button (FireFox)</li><li>Refresh the page by pressing <b>F5</b></li><li>Click on the first row entry</li><li>Select the <b>Headers</b> tab on the Right panel</li><li>Find <b>'cookie:'</b> in the <b>Request Headers</b> section</li><li><b>Select</b> and <b>Copy</b> the whole cookie string <i>(everything after 'cookie: ')</i> and <b>Paste</b> here.</li></ol>".to_string(),
                    "https://wiki.servarr.com/useful-tools#finding-cookies",
                ),
                "info_useragent" => (
                    "How to get the User-Agent".to_string(),
                    "<ol><li>From the same place you fetched the cookie,</li><li>Find <b>'user-agent:'</b> in the <b>Request Headers</b> section</li><li><b>Select</b> and <b>Copy</b> the whole user-agent string <i>(everything after 'user-agent: ')</i> and <b>Paste</b> here.</li></ol>".to_string(),
                    "https://wiki.servarr.com/useful-tools#finding-cookies",
                ),
                "info_flaresolverr" => (
                    "FlareSolverr Info".to_string(),
                    "This site may use Cloudflare DDoS Protection, therefore Prowlarr requires <a href=\"https://wiki.servarr.com/prowlarr/faq#can-i-use-flaresolverr-indexers\" target=\"_blank\" rel=\"noreferrer\">FlareSolverr</a> to access it.".to_string(),
                    "https://wiki.servarr.com/prowlarr/faq#can-i-use-flaresolverr-indexers",
                ),
                _ => (
                    format!("About {indexer_name} Categories"),
                    format!("{indexer_name} does not return categories in its search results. To sync to your apps, include 8000(Other) in your Apps' Sync Categories."),
                    "https://wiki.servarr.com/prowlarr/faq#prowlarr-will-not-sync-x-indexer-to-app",
                ),
            };
            field.insert("label".into(), json!(label));
            field.insert("helpLink".into(), json!(link));
            json!(value)
        }
        _ => opt_str(&setting.default),
    };
    field.insert("value".into(), value);
    without_nulls(field)
}

/// A definition's settings as the resource lists them, the CAPTCHA field
/// added when the login asks for one.
fn extra_settings(
    def: &CardigannDefinition,
    settings: Vec<SettingsField>,
    always_captcha: bool,
) -> Vec<SettingsField> {
    let mut settings = settings;
    let has_captcha = def.login.as_ref().is_some_and(|l| l.captcha);
    if has_captcha
        && (always_captcha
            || !settings
                .iter()
                .any(|s| s.kind.as_deref() == Some("cardigannCaptcha")))
    {
        settings.push(SettingsField {
            name: Some("cardigannCaptcha".into()),
            kind: Some("cardigannCaptcha".into()),
            label: Some("CAPTCHA".into()),
            ..Default::default()
        });
    }
    settings
}

fn cardigann_provider(entry: &mut Map<String, Value>) {
    entry.insert("implementation".into(), json!(CARDIGANN));
    entry.insert("implementationName".into(), json!(CARDIGANN));
    entry.insert("protocol".into(), json!("torrent"));
    entry.insert("supportsRss".into(), json!(true));
    entry.insert("supportsSearch".into(), json!(true));
    entry.insert("supportsRedirect".into(), json!(false));
    entry.insert("supportsPagination".into(), json!(false));
}

/// `Cardigann.GetDefinition`: a definition's schema entry.
fn cardigann_template(def: &CardigannDefinition) -> Result<Value, String> {
    let name = def.name.as_deref().ok_or("no name")?;
    let links = urls(&def.links).ok_or("no links")?;
    let mut caps = Capabilities::default();
    if let Some(c) = def.caps.as_ref() {
        caps.parse_modes(c.modes.as_ref())?;
        caps.supports_raw_search = c.allowrawsearch;
        caps.add_cardigann_categories(def)?;
    }
    let settings = def
        .settings
        .clone()
        .unwrap_or_else(CardigannDefinition::default_settings);
    let mut fields = cardigann_fields();
    if let Some(f) = fields.first_mut() {
        f["value"] = json!(def.file);
    }
    fields.extend(
        extra_settings(def, settings, true)
            .iter()
            .enumerate()
            .map(|(i, s)| cardigann_field(name, s, i)),
    );
    let mut entry = Map::new();
    cardigann_provider(&mut entry);
    entry.insert("name".into(), json!(name));
    entry.insert("fields".into(), Value::Array(fields));
    entry.insert("configContract".into(), json!("CardigannSettings"));
    entry.insert("infoLink".into(), json!(info_link(&def.file)));
    entry.insert("tags".into(), json!([]));
    entry.insert("presets".into(), json!([]));
    entry.insert("definitionName".into(), json!(def.file));
    entry.insert("indexerUrls".into(), links);
    entry.insert("legacyUrls".into(), urls(&def.legacylinks).unwrap_or(Value::Null));
    entry.insert("description".into(), opt_str(&def.description));
    entry.insert("language".into(), opt_str(&def.language));
    entry.insert("enable".into(), json!(true));
    entry.insert("redirect".into(), json!(false));
    entry.insert("appProfileId".into(), json!(0));
    entry.insert("privacy".into(), json!(privacy_of(def.kind.as_deref())));
    entry.insert("capabilities".into(), caps.to_json());
    entry.insert("priority".into(), json!(25));
    entry.insert("downloadClientId".into(), json!(0));
    entry.insert("added".into(), json!("0001-01-01T00:00:00Z"));
    entry.insert("sortName".into(), json!(normalize_title(name)));
    Ok(without_nulls(entry))
}

/// What `MapCardigannDefinition` sets on a stored indexer, up to the first
/// failure, and whether it failed.
#[derive(Default)]
struct CardigannMapping {
    extra: Option<Vec<SettingsField>>,
    indexer_urls: Option<Value>,
    legacy_urls: Option<Value>,
    description: Option<String>,
    language: Option<String>,
    encoding: Option<&'static str>,
    privacy: Option<&'static str>,
    capabilities: Option<Capabilities>,
    failed: bool,
}

fn map_cardigann(defs: &Definitions, file: &str) -> CardigannMapping {
    let mut m = CardigannMapping::default();
    let Ok(def) = defs.load(file) else {
        m.failed = true;
        return m;
    };
    let settings = def.settings.clone().unwrap_or_default();
    m.extra = Some(extra_settings(&def, settings, false));
    let Some(links) = urls(&def.links) else {
        m.failed = true;
        return m;
    };
    m.indexer_urls = Some(links);
    m.legacy_urls = urls(&def.legacylinks);
    m.description = def.description.clone();
    m.language = def.language.clone();
    let Some(encoding) = def.encoding.as_deref().and_then(encoding_name) else {
        m.failed = true;
        return m;
    };
    m.encoding = Some(encoding);
    m.privacy = Some(privacy_of(def.kind.as_deref()));
    let caps = m.capabilities.insert(Capabilities::default());
    let Some(c) = def.caps.as_ref() else {
        m.failed = true;
        return m;
    };
    if caps.parse_modes(c.modes.as_ref()).is_err() {
        m.failed = true;
        return m;
    }
    caps.supports_raw_search = c.allowrawsearch;
    if caps.add_cardigann_categories(&def).is_err() {
        m.failed = true;
    }
    m
}

// ---------------------------------------------------------------------------
// Stored indexers.

/// The value a stored setting has, by dotted field name.
fn lookup<'a>(settings: &'a Value, name: &str) -> Option<&'a Value> {
    name.split('.').try_fold(settings, |v, part| v.get(part))
}

/// `SchemaBuilder.ToSchema` over stored settings: each field with the
/// stored value, a secret masked; a value the row does not have is the
/// type's default where that is a number or a boolean, else left out.
///
/// Apart from `unarr_api::schemas::render_fields` on purpose: that one
/// leaves out every value a row lacks, which is what the Sonarr and Radarr
/// goldens show of their providers; Prowlarr's goldens show the default of
/// a number or boolean field the stored settings lack (a field the class
/// gained after the row was written), and this crate cannot call the API's.
/// One shared function would change the other originals' rule without a
/// golden of theirs to say it should.
fn render_fields(fields: &[Value], settings: &Value) -> Vec<Value> {
    fields
        .iter()
        .map(|f| {
            let mut field = f.clone();
            if let Some(obj) = field.as_object_mut() {
                let name = obj.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                let secret = matches!(
                    obj.get("privacy").and_then(Value::as_str),
                    Some("apiKey" | "password")
                );
                match lookup(settings, &name) {
                    Some(Value::Null) => {
                        obj.remove("value");
                    }
                    Some(v) if secret && v.as_str() != Some("") => {
                        obj.insert("value".into(), json!(PRIVATE_VALUE));
                    }
                    Some(v) => {
                        obj.insert("value".into(), v.clone());
                    }
                    None => {
                        if !matches!(obj.get("value"), Some(Value::Bool(_) | Value::Number(_))) {
                            obj.remove("value");
                        }
                    }
                }
            }
            field
        })
        .collect()
}

struct Builder<'a> {
    defs: &'a Definitions,
    native: OnceLock<Vec<Value>>,
}

impl<'a> Builder<'a> {
    fn new(defs: &'a Definitions) -> Self {
        Builder {
            defs,
            native: OnceLock::new(),
        }
    }

    /// The schema entry an implementation's stored indexers start from:
    /// its generic entry, not a preset.
    fn native_base(&self, implementation: &str) -> Option<&Value> {
        let native = self.native.get_or_init(native_entries);
        let mine: Vec<&Value> = native
            .iter()
            .filter(|e| str_of(e, "implementation") == implementation)
            .collect();
        mine.iter()
            .find(|e| str_of(e, "name").starts_with("Generic "))
            .or_else(|| {
                mine.iter()
                    .find(|e| str_of(e, "name") == str_of(e, "implementationName"))
            })
            .or_else(|| mine.first())
            .copied()
    }

    fn build(&self, row: &IndexerRow, strict: bool) -> Option<Value> {
        let mut entry = if row.implementation == CARDIGANN {
            self.cardigann(row, strict)?
        } else {
            self.native(row)?
        };
        entry.insert("id".into(), json!(row.id));
        entry.insert("name".into(), json!(row.name));
        entry.insert("configContract".into(), json!(row.config_contract));
        entry.insert("tags".into(), json!(row.tags));
        entry.insert("enable".into(), json!(row.enable));
        entry.insert("redirect".into(), json!(row.redirect));
        entry.insert("priority".into(), json!(row.priority));
        entry.insert("appProfileId".into(), json!(row.app_profile_id));
        entry.insert("downloadClientId".into(), json!(row.download_client_id));
        entry.insert("added".into(), json!(crate::time::format_utc(row.added)));
        entry.insert("sortName".into(), json!(normalize_title(&row.name)));
        entry.remove("presets");
        Some(without_nulls(entry))
    }

    fn native(&self, row: &IndexerRow) -> Option<Map<String, Value>> {
        let base = self.native_base(&row.implementation)?;
        let mut entry = base.as_object()?.clone();
        let fields = base["fields"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        entry.insert(
            "fields".into(),
            Value::Array(render_fields(fields, &row.settings)),
        );
        if matches!(row.implementation.as_str(), "Newznab" | "Torznab") {
            // `GetBaseUrlFromSettings` and `GetCapabilitiesFromSettings`.
            let stored_caps = !row.settings["capabilities"].is_null();
            let url = if stored_caps {
                row.settings["baseUrl"].clone()
            } else {
                json!("")
            };
            entry.insert("indexerUrls".into(), json!([url]));
            entry.insert(
                "capabilities".into(),
                Capabilities::from_stored(&row.settings).to_json(),
            );
        }
        Some(entry)
    }

    fn cardigann(&self, row: &IndexerRow, strict: bool) -> Option<Map<String, Value>> {
        let file = row.settings["definitionFile"].as_str().unwrap_or("");
        let m = map_cardigann(self.defs, file);
        if m.failed && strict {
            return None;
        }
        let mut fields = render_fields(&cardigann_fields(), &row.settings);
        let extra_data = row.settings["extraFieldData"].as_object();
        for (i, setting) in m.extra.iter().flatten().enumerate() {
            let mut field = cardigann_field(&row.name, setting, i);
            if field["type"] != "info" {
                if let Some(v) = setting
                    .name
                    .as_deref()
                    .and_then(|n| extra_data.and_then(|d| d.get(n)))
                {
                    if let Some(obj) = field.as_object_mut() {
                        if v.is_null() {
                            obj.remove("value");
                        } else {
                            obj.insert("value".into(), v.clone());
                        }
                    }
                }
            }
            fields.push(field);
        }
        let mut entry = Map::new();
        cardigann_provider(&mut entry);
        entry.insert("fields".into(), Value::Array(fields));
        entry.insert("definitionName".into(), json!(file));
        entry.insert("infoLink".into(), json!(info_link(file)));
        entry.insert("indexerUrls".into(), m.indexer_urls.unwrap_or(Value::Null));
        entry.insert("legacyUrls".into(), m.legacy_urls.unwrap_or(Value::Null));
        entry.insert("description".into(), opt_str(&m.description));
        entry.insert("language".into(), opt_str(&m.language));
        entry.insert("encoding".into(), m.encoding.map_or(Value::Null, |e| json!(e)));
        entry.insert("privacy".into(), json!(m.privacy.unwrap_or("public")));
        entry.insert(
            "capabilities".into(),
            m.capabilities.as_ref().map_or(Value::Null, Capabilities::to_json),
        );
        Some(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HD-Torrents moved to a Cardigann definition: the original marks its
    /// class obsolete, so the schema no longer offers it, an indexer of it
    /// stays, and the health check reports it.
    #[test]
    fn hd_torrents_is_obsolete() {
        assert!(!native_entries()
            .iter()
            .any(|e| str_of(e, "implementation") == "HDTorrents"));
        assert!(is_known_implementation("HDTorrents"));
        assert!(crate::health::OBSOLETE_INDEXERS.contains(&"HDTorrents"));
    }

    /// Secret Cinema moved to a Torznab definition: obsolete, as
    /// HD-Torrents.
    #[test]
    fn secret_cinema_is_obsolete() {
        assert!(!native_entries()
            .iter()
            .any(|e| str_of(e, "implementation") == "SecretCinema"));
        assert!(is_known_implementation("SecretCinema"));
        assert!(crate::health::OBSOLETE_INDEXERS.contains(&"SecretCinema"));
    }

    #[test]
    fn sort_name_drops_articles_and_punctuation() {
        assert_eq!(normalize_title("The Pirate Bay"), "pirate bay");
        assert_eq!(normalize_title("kickasstorrents.ws"), "kickasstorrents ws");
        assert_eq!(normalize_title("altHUB"), "althub");
    }

    #[test]
    fn encodings_take_dotnet_names() {
        assert_eq!(encoding_name("UTF-8"), Some("Unicode (UTF-8)"));
        assert_eq!(encoding_name("windows-1251"), Some("Cyrillic (Windows)"));
        assert_eq!(encoding_name("nope"), None);
    }
}
