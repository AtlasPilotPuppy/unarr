//! GazelleGames (`Definitions/GazelleGames.cs`): its `api.php` with the
//! key in `X-API-Key`; the answer's groups and their torrents are objects
//! keyed by id, read in the answer's order; a group's platforms (its
//! "artists") are its categories.

use serde_json::{Map, Value};

use super::gazelle::by_date_desc;
use super::util::{self, add_query_param, combine_path, html_decode, ACCEPT_JSON};
use super::{map_all, Chain, ParseError, Side, Site, Spec};
use crate::prowlarr::caps::Capabilities;
use crate::prowlarr::cardigann::http::{self, Response};
use crate::prowlarr::cardigann::jsonpath::{self, Json};
use crate::prowlarr::categories::IndexerCategory;
use crate::prowlarr::release::{Protocol, Release, Torrent};
use crate::prowlarr::search::Criteria;

static GAZELLE_GAMES: Spec = Spec::torrent("GazelleGames", &["https://gazellegames.net/"]);

/// `GazelleGames.SetCapabilities`: platform names and the four numbered
/// categories.
const CATEGORIES: &[(&str, &str, &str)] = &[
    ("Mac", "ConsoleOther", "Mac"),
    ("iOS", "PCMobileiOS", "iOS"),
    ("Apple Bandai Pippin", "ConsoleOther", "Apple Bandai Pippin"),
    ("Apple II", "ConsoleOther", "Apple II"),
    ("Android", "PCMobileAndroid", "Android"),
    ("DOS", "PCGames", "DOS"),
    ("Windows", "PCGames", "Windows"),
    ("Xbox", "ConsoleXBox", "Xbox"),
    ("Xbox 360", "ConsoleXBox360", "Xbox 360"),
    ("Game Boy", "ConsoleOther", "Game Boy"),
    ("Game Boy Advance", "ConsoleOther", "Game Boy Advance"),
    ("Game Boy Color", "ConsoleOther", "Game Boy Color"),
    ("NES", "ConsoleOther", "NES"),
    ("Nintendo 64", "ConsoleOther", "Nintendo 64"),
    ("Nintendo 3DS", "ConsoleOther", "Nintendo 3DS"),
    ("New Nintendo 3DS", "ConsoleOther", "New Nintendo 3DS"),
    ("Nintendo DS", "ConsoleNDS", "Nintendo DS"),
    ("Nintendo GameCube", "ConsoleOther", "Nintendo GameCube"),
    ("Pokemon Mini", "ConsoleOther", "Pokemon Mini"),
    ("SNES", "ConsoleOther", "SNES"),
    ("Switch", "ConsoleOther", "Switch"),
    ("Switch 2", "ConsoleOther", "Switch 2"),
    ("Virtual Boy", "ConsoleOther", "Virtual Boy"),
    ("Wii", "ConsoleWii", "Wii"),
    ("Wii U", "ConsoleWiiU", "Wii U"),
    ("PlayStation 1", "ConsoleOther", "PlayStation 1"),
    ("PlayStation 2", "ConsoleOther", "PlayStation 2"),
    ("PlayStation 3", "ConsolePS3", "PlayStation 3"),
    ("PlayStation 4", "ConsolePS4", "PlayStation 4"),
    ("PlayStation Portable", "ConsolePSP", "PlayStation Portable"),
    ("PlayStation Vita", "ConsolePSVita", "PlayStation Vita"),
    ("Dreamcast", "ConsoleOther", "Dreamcast"),
    ("Game Gear", "ConsoleOther", "Game Gear"),
    ("Master System", "ConsoleOther", "Master System"),
    ("Mega Drive", "ConsoleOther", "Mega Drive"),
    ("Pico", "ConsoleOther", "Pico"),
    ("Saturn", "ConsoleOther", "Saturn"),
    ("SG-1000", "ConsoleOther", "SG-1000"),
    ("Atari 2600", "ConsoleOther", "Atari 2600"),
    ("Atari 5200", "ConsoleOther", "Atari 5200"),
    ("Atari 7800", "ConsoleOther", "Atari 7800"),
    ("Atari Jaguar", "ConsoleOther", "Atari Jaguar"),
    ("Atari Lynx", "ConsoleOther", "Atari Lynx"),
    ("Atari ST", "ConsoleOther", "Atari ST"),
    ("Amstrad CPC", "ConsoleOther", "Amstrad CPC"),
    ("Bandai WonderSwan", "ConsoleOther", "Bandai WonderSwan"),
    (
        "Bandai WonderSwan Color",
        "ConsoleOther",
        "Bandai WonderSwan Color",
    ),
    ("Commodore 64", "ConsoleOther", "Commodore 64"),
    ("Commodore 128", "ConsoleOther", "Commodore 128"),
    ("Commodore Amiga", "ConsoleOther", "Commodore Amiga"),
    ("Amiga CD32", "ConsoleOther", "Amiga CD32"),
    ("Commodore Plus-4", "ConsoleOther", "Commodore Plus-4"),
    ("Commodore VIC-20", "ConsoleOther", "Commodore VIC-20"),
    ("NEC PC-98", "ConsoleOther", "NEC PC-98"),
    ("NEC PC-FX", "ConsoleOther", "NEC PC-FX"),
    ("NEC SuperGrafx", "ConsoleOther", "NEC SuperGrafx"),
    ("NEC TurboGrafx-16", "ConsoleOther", "NEC TurboGrafx-16"),
    ("ZX Spectrum", "ConsoleOther", "ZX Spectrum"),
    ("MSX", "ConsoleOther", "MSX"),
    ("MSX 2", "ConsoleOther", "MSX 2"),
    ("Game.com", "ConsoleOther", "Game.com"),
    ("Gizmondo", "ConsoleOther", "Gizmondo"),
    ("V.Smile", "ConsoleOther", "V.Smile"),
    ("CreatiVision", "ConsoleOther", "CreatiVision"),
    ("Board Game", "ConsoleOther", "Board Game"),
    ("Card Game", "ConsoleOther", "Card Game"),
    ("Miniature Wargames", "ConsoleOther", "Miniature Wargames"),
    ("Pen and Paper RPG", "ConsoleOther", "Pen and Paper RPG"),
    ("3DO", "ConsoleOther", "3DO"),
    ("Casio Loopy", "ConsoleOther", "Casio Loopy"),
    ("Casio PV-1000", "ConsoleOther", "Casio PV-1000"),
    ("Colecovision", "ConsoleOther", "Colecovision"),
    ("Emerson Arcadia 2001", "ConsoleOther", "Emerson Arcadia 2001"),
    ("Entex Adventure Vision", "ConsoleOther", "Entex Adventure Vision"),
    (
        "Epoch Super Casette Vision",
        "ConsoleOther",
        "Epoch Super Casette Vision",
    ),
    ("Fairchild Channel F", "ConsoleOther", "Fairchild Channel F"),
    ("Funtech Super Acan", "ConsoleOther", "Funtech Super Acan"),
    ("GamePark GP32", "ConsoleOther", "GamePark GP32"),
    (
        "General Computer Vectrex",
        "ConsoleOther",
        "General Computer Vectrex",
    ),
    ("Interactive DVD", "ConsoleOther", "Interactive DVD"),
    ("Linux", "ConsoleOther", "Linux"),
    ("Hartung Game Master", "ConsoleOther", "Hartung Game Master"),
    (
        "Magnavox-Phillips Odyssey",
        "ConsoleOther",
        "Magnavox-Phillips Odyssey",
    ),
    ("Mattel Intellivision", "ConsoleOther", "Mattel Intellivision"),
    ("Memotech MTX", "ConsoleOther", "Memotech MTX"),
    ("Miles Gordon Sam Coupe", "ConsoleOther", "Miles Gordon Sam Coupe"),
    ("Nokia N-Gage", "ConsoleOther", "Nokia N-Gage"),
    ("Oculus Quest", "ConsoleOther", "Oculus Quest"),
    ("Ouya", "ConsoleOther", "Ouya"),
    ("Philips Videopac+", "ConsoleOther", "Philips Videopac+"),
    ("Philips CD-i", "ConsoleOther", "Philips CD-i"),
    ("Phone/PDA", "ConsoleOther", "Phone/PDA"),
    ("RCA Studio II", "ConsoleOther", "RCA Studio II"),
    ("Sharp X1", "ConsoleOther", "Sharp X1"),
    ("Sharp X68000", "ConsoleOther", "Sharp X68000"),
    ("SNK Neo Geo", "ConsoleOther", "SNK Neo Geo"),
    ("SNK Neo Geo Pocket", "ConsoleOther", "SNK Neo Geo Pocket"),
    ("Taito Type X", "ConsoleOther", "Taito Type X"),
    ("Tandy Color Computer", "ConsoleOther", "Tandy Color Computer"),
    ("Tangerine Oric", "ConsoleOther", "Tangerine Oric"),
    ("Thomson MO5", "ConsoleOther", "Thomson MO5"),
    ("Watara Supervision", "ConsoleOther", "Watara Supervision"),
    ("Retro - Other", "ConsoleOther", "Retro - Other"),
    ("1", "PCGames", "Games"),
    ("2", "PC0day", "Applications"),
    ("3", "BooksEBook", "E-Books"),
    ("4", "AudioOther", "OST"),
];

/// GazelleGames with its settings.
pub struct GazelleGames {
    base_url: String,
    apikey: String,
    passkey: String,
    search_group_names: bool,
    freeleech_only: bool,
}

pub fn site(implementation: &str, settings: &Value) -> Option<Box<dyn Site>> {
    if implementation != "GazelleGames" {
        return None;
    }
    let s = |k: &str| settings[k].as_str().unwrap_or("").to_string();
    Some(Box::new(GazelleGames {
        base_url: super::base_url_of(&GAZELLE_GAMES, settings),
        apikey: s("apikey"),
        passkey: s("passkey"),
        search_group_names: settings["searchGroupNames"].as_bool().unwrap_or(false),
        freeleech_only: settings["freeleechOnly"].as_bool().unwrap_or(false),
    }))
}

/// A token of the ordered reader as the JSON models read it.
fn value_of(j: &Json) -> Value {
    match j {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Integer(n) => Value::from(*n),
        Json::BigInteger(s) => Value::String(s.clone()),
        Json::Float(f) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
        Json::String(s) => Value::String(s.clone()),
        Json::Date(d) => Value::String(d.value.format("%Y-%m-%dT%H:%M:%S%.f").to_string()),
        Json::Array(a) => Value::Array(a.iter().map(value_of).collect()),
        Json::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), value_of(v)))
                .collect::<Map<_, _>>(),
        ),
    }
}

/// A property of an ordered object, ignoring case as Newtonsoft does.
fn member<'a>(j: &'a Json, name: &str) -> Option<&'a Json> {
    let Json::Object(o) = j else {
        return None;
    };
    o.iter()
        .find(|(k, _)| k == name)
        .or_else(|| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)))
        .map(|(_, v)| v)
}

/// `Dictionary<int, T>` of an object: its entries in order, each key read
/// as a number.
fn entries(j: &Json) -> Result<Vec<(i64, &Json)>, ParseError> {
    let Json::Object(o) = j else {
        return Ok(Vec::new());
    };
    o.iter()
        .map(|(k, v)| {
            k.trim().parse::<i64>().map(|n| (n, v)).map_err(|_| {
                ParseError::Other(format!(
                    "Could not convert string '{k}' to dictionary key type 'System.Int32'."
                ))
            })
        })
        .collect()
}

impl GazelleGames {
    fn info_url(&self, group: i64, torrent: i64) -> String {
        let u = combine_path(&self.base_url, "/torrents.php");
        add_query_param(
            &add_query_param(&u, "id", &group.to_string()),
            "torrentid",
            &torrent.to_string(),
        )
    }

    fn download_url(&self, torrent: i64) -> String {
        let u = combine_path(&self.base_url, "/torrents.php");
        let u = add_query_param(
            &add_query_param(&u, "action", "download"),
            "id",
            &torrent.to_string(),
        );
        add_query_param(
            &add_query_param(&u, "authkey", "prowlarr"),
            "torrent_pass",
            &self.passkey,
        )
    }

    /// `GetTitle`.
    fn title(group: &Value, t: &Value) -> String {
        static YEAR: util::Re = util::Re::new(|| util::regex(r"\b(?:19|20|21)\d{2}\b"));
        let mut title = html_decode(&util::text(t, "releaseTitle").unwrap_or_default());
        if let Some(year) = util::opt_int(group, "year").filter(|y| *y > 0) {
            if !title.trim().is_empty() && !util::is_match(&YEAR, &title) {
                title.push_str(&format!(" ({year})"));
            }
        }
        if let Some(rt) = util::text(t, "remasterTitle").filter(|r| !r.trim().is_empty()) {
            let year = util::text(t, "remasterYear").unwrap_or_default();
            title.push_str(&format!(" [{}]", format!("{} {year}", html_decode(&rt)).trim()));
        }
        let mut flags: Vec<String> = vec![format!(
            "{} {}",
            util::text(t, "format").unwrap_or_default(),
            util::text(t, "encoding").unwrap_or_default()
        )
        .trim()
        .to_string()];
        let artists = util::items(group, "artists");
        if !artists.is_empty() {
            flags.push(
                artists
                    .iter()
                    .map(|a| util::text(a, "name").unwrap_or_default())
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
        for key in ["language", "region", "miscellaneous"] {
            if let Some(v) = util::text(t, key) {
                flags.push(v);
            }
        }
        if util::int(t, "dupable") == 1 {
            flags.push("Trumpable".into());
        }
        let flags: Vec<String> = flags.into_iter().filter(|f| !f.trim().is_empty()).collect();
        if !flags.is_empty() {
            title.push_str(&format!(" [{}]", flags.join(" / ")));
        }
        if let Some(dox) = util::text(t, "GameDOXType").filter(|d| !d.trim().is_empty()) {
            title.push_str(&format!(" [{}]", dox.trim()));
        }
        title
    }
}

/// `Enum.TryParse<GazelleGamesFreeTorrent>(text, ignoreCase: true)`: a
/// number or a name, `Normal` when neither.
fn free_torrent(text: Option<String>) -> i64 {
    let Some(t) = text else {
        return 0;
    };
    let t = t.trim();
    if let Ok(n) = t.parse::<i64>() {
        return n;
    }
    match t.to_ascii_lowercase().as_str() {
        "freeleech" => 1,
        "neutral" => 2,
        "either" => 3,
        _ => 0,
    }
}

impl Site for GazelleGames {
    fn spec(&self) -> &Spec {
        &GAZELLE_GAMES
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn capabilities(&self) -> Capabilities {
        let mut caps = Capabilities::default();
        map_all(&mut caps, CATEGORIES);
        caps
    }

    fn requests(&self, c: &Criteria, caps: &Capabilities) -> Chain {
        let mut p: Vec<(String, String)> = [
            ("request", "search"),
            ("search_type", "torrents"),
            ("empty_groups", "filled"),
            ("order_by", "time"),
            ("order_way", "desc"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let term = util::sanitized(c.search_term.as_deref());
        if !term.trim().is_empty() {
            let key = if self.search_group_names {
                "groupname"
            } else {
                "searchstr"
            };
            p.push((key.into(), term.replace('.', " ")));
        }
        let mut cats: Vec<String> = Vec::new();
        for cat in caps.categories.map_to_trackers(&c.categories) {
            if !cats.contains(&cat) && !cat.chars().all(|ch| ch.is_ascii_digit()) {
                cats.push(cat);
            }
        }
        for cat in cats {
            p.push(("artistcheck[]".into(), cat));
        }
        if self.freeleech_only {
            p.push(("freetorrent".into(), "1".into()));
        }
        if let Some(min) = c
            .min_size
            .filter(|s| *s > 0)
            .map(|s| s / 1024 / 1024)
            .filter(|s| *s > 0)
        {
            p.push(("sizesmall".into(), min.to_string()));
        }
        if let Some(max) = c
            .max_size
            .filter(|s| *s > 0)
            .map(|s| s / 1024 / 1024)
            .filter(|s| *s > 0)
        {
            p.push(("sizeslarge".into(), max.to_string()));
        }
        let url = format!(
            "{}/api.php?{}",
            self.base_url.trim().trim_end_matches('/'),
            http::query_string(&p, encoding_rs::UTF_8, "&")
        );
        let mut r = util::built_request(http::Method::Get, &url);
        r.set_header("Accept", Some(ACCEPT_JSON));
        r.set_header("X-API-Key", Some(&self.apikey));
        Chain::single(r)
    }

    fn parse(&self, r: &Response, caps: &Capabilities, _side: &mut Side) -> Result<Vec<Release>, ParseError> {
        if r.status != 200 {
            return Err(ParseError::Indexer(format!(
                "Unexpected response status {} code from indexer request",
                super::gazelle::status_name(r.status)
            )));
        }
        let content_type = r.content_type().unwrap_or("");
        if !content_type.contains(ACCEPT_JSON) {
            return Err(ParseError::Indexer(format!(
                "Unexpected response header {content_type} from indexer request, expected {ACCEPT_JSON}"
            )));
        }
        let text = r.content();
        let json = jsonpath::parse(text.trim_start_matches('\u{feff}')).map_err(ParseError::Other)?;
        let mut out = Vec::new();
        let status = match member(&json, "status") {
            Some(Json::String(s)) => s.clone(),
            _ => String::new(),
        };
        let Some(response) =
            member(&json, "response").filter(|r| status == "success" && matches!(r, Json::Object(_)))
        else {
            return Ok(out);
        };
        for (group_id, group_json) in entries(response)? {
            let group = value_of(group_json);
            let Some(torrents_json) = member(group_json, "torrents").filter(|t| matches!(t, Json::Object(_)))
            else {
                continue;
            };
            let mut torrents = Vec::new();
            for (id, t) in entries(torrents_json)? {
                let t = value_of(t);
                let kind = util::text(&t, "torrentType").ok_or_else(|| {
                    ParseError::Other("Object reference not set to an instance of an object.".into())
                })?;
                if kind.to_uppercase() == "TORRENT" {
                    torrents.push((id, t));
                }
            }
            let mut categories: Vec<IndexerCategory> = Vec::new();
            for a in util::items(&group, "artists") {
                for c in caps
                    .categories
                    .map_tracker_desc_to_newznab(&util::text(a, "name").unwrap_or_default())
                {
                    if !categories.iter().any(|k| k.id == c.id) {
                        categories.push(c);
                    }
                }
            }
            for (id, t) in torrents {
                let free = free_torrent(util::text(&t, "freeTorrent"));
                let down = if matches!(free, 1 | 2) || util::flag(&t, "lowSeedFL") {
                    0.0
                } else {
                    1.0
                };
                if self.freeleech_only && down != 0.0 {
                    continue;
                }
                let info = self.info_url(group_id, id);
                if categories.is_empty() {
                    categories = caps
                        .categories
                        .map_tracker_to_newznab(&util::int(&t, "categoryId").to_string());
                }
                let seeders = util::int(&t, "seeders");
                let mut rel = Release::new(Protocol::Torrent);
                rel.guid = Some(info.clone());
                rel.info_url = Some(info);
                rel.download_url = Some(self.download_url(id));
                rel.title = Some(Self::title(&group, &t));
                rel.categories = categories.clone();
                rel.files = Some(util::int(&t, "fileCount") as i32);
                rel.size = Some(util::parse_long(util::text(&t, "size").as_deref())?);
                rel.grabs = util::opt_int(&t, "snatched").map(|n| n as i32);
                rel.publish_date = util::json_date(&t, "time");
                rel.torrent = Some(Torrent {
                    seeders: Some(seeders as i32),
                    peers: Some((util::int(&t, "leechers") + seeders) as i32),
                    scene: Some(util::int(&t, "scene") == 1),
                    download_volume_factor: Some(down),
                    upload_volume_factor: Some(if free == 2 { 0.0 } else { 1.0 }),
                    minimum_seed_time: Some(288000),
                    ..Torrent::default()
                });
                out.push(rel);
            }
        }
        Ok(by_date_desc(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prowlarr::natives::testing;

    /// The Switch 2 platform is a category: Console/Other, and the custom
    /// category the original's schema gives it.
    #[test]
    fn the_switch_2_is_a_category() {
        let site = site("GazelleGames", &serde_json::json!({})).expect("the class");
        let ids: Vec<i32> = site
            .capabilities()
            .categories
            .map_tracker_to_newznab("Switch 2")
            .iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(
            ids,
            [crate::prowlarr::natives::std_cat("ConsoleOther").id, 121218]
        );
    }

    fn fetch(file: &str) -> Vec<Release> {
        let settings = serde_json::json!({"apikey": "somekey"});
        let site = site("GazelleGames", &settings).expect("the class");
        let criteria = Criteria {
            categories: vec![2000],
            ..Criteria::default()
        };
        testing::fetch(site.as_ref(), file, "application/json", &criteria)
    }

    /// `GazelleGamesFixture.should_parse_recent_feed_from_GazelleGames`.
    #[test]
    fn gazelle_games_parses_its_recent_feed() {
        let releases = fetch("GazelleGames/recentfeed.json");
        assert_eq!(releases.len(), 1462);
        let r = &releases[0];
        assert_eq!(
            r.title.as_deref(),
            Some("Microsoft_Flight_Simulator-HOODLUM (2020) [Windows / Multi-Language / Full ISO]")
        );
        assert_eq!(
            r.download_url.as_deref(),
            Some("https://gazellegames.net/torrents.php?action=download&id=303216&authkey=prowlarr&torrent_pass=")
        );
        assert_eq!(
            r.info_url.as_deref(),
            Some("https://gazellegames.net/torrents.php?id=84781&torrentid=303216")
        );
        assert_eq!(r.comment_url, None);
        assert_eq!(r.indexer, "GazelleGames");
        assert_eq!(
            r.publish_date.map(|d| d.to_rfc3339()).as_deref(),
            Some("2022-07-25T06:39:11+00:00")
        );
        assert_eq!(r.size, Some(80077617780));
        let t = r.torrent.as_ref().expect("a torrent");
        assert_eq!((t.info_hash.as_deref(), t.magnet_url.as_deref()), (None, None));
        assert_eq!((t.peers, t.seeders), (Some(383), Some(383)));
        assert_eq!((r.imdb_id, r.tmdb_id, r.tvdb_id), (0, 0, 0));
        assert_eq!(
            (t.download_volume_factor, t.upload_volume_factor),
            (Some(1.0), Some(1.0))
        );
    }

    /// `GazelleGamesFixture.should_not_error_if_empty_response`.
    #[test]
    fn gazelle_games_reads_an_empty_answer() {
        assert!(fetch("GazelleGames/recentfeed-empty.json").is_empty());
    }
}
