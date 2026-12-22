//! The SpeedApp family (`SpeedApp/SpeedAppBase.cs`): SpeedApp.io and
//! RetroFlix. A JSON API (`api/torrent`) with a bearer key the login
//! (`api/login`, e-mail and password as JSON) hands out and the indexer's
//! settings keep.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

use super::util::{self, Nvc, ACCEPT_JSON};
use super::{map_all, params, Chain, Login, LoginState, ParseError, Side, Site, Spec};
use crate::prowlarr::caps::Capabilities;
use crate::prowlarr::cardigann::http::{Method, Request, Response};
use crate::prowlarr::release::{Protocol, Release, Torrent};
use crate::prowlarr::search::{Criteria, Kind};
use crate::sync::Recover;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Variant {
    SpeedApp,
    RetroFlix,
}

static SPEEDAPP: Spec = Spec {
    page_size: 100,
    supports_pagination: true,
    legacy_urls: &["https://speedapp.io"],
    ..Spec::torrent("SpeedApp", &["https://speedapp.io/"])
};
static RETROFLIX: Spec = Spec {
    page_size: 100,
    supports_pagination: true,
    legacy_urls: &["https://retroflix.net/"],
    rate_limit: Duration::from_millis(2100),
    ..Spec::torrent("RetroFlix", &["https://retroflix.club/"])
};

/// A SpeedApp site with its settings (`SpeedAppSettings`).
pub struct SpeedApp {
    variant: Variant,
    spec: &'static Spec,
    base_url: String,
    email: String,
    password: String,
    /// `Settings.ApiKey`, which a login replaces.
    api_key: Mutex<String>,
    saved: AtomicBool,
}

pub fn site(implementation: &str, settings: &Value) -> Option<Box<dyn Site>> {
    let (variant, spec) = match implementation {
        "SpeedApp" => (Variant::SpeedApp, &SPEEDAPP),
        "RetroFlix" => (Variant::RetroFlix, &RETROFLIX),
        _ => return None,
    };
    let s = |k: &str| settings[k].as_str().unwrap_or("").to_string();
    Some(Box::new(SpeedApp {
        variant,
        spec,
        base_url: super::base_url_of(spec, settings),
        email: s("email"),
        password: s("password"),
        api_key: Mutex::new(s("apiKey")),
        saved: AtomicBool::new(false),
    }))
}

impl SpeedApp {
    fn api_key(&self) -> String {
        self.api_key.lock().recover().clone()
    }

    fn minimum_seed_time(&self) -> i64 {
        match self.variant {
            Variant::SpeedApp => 172800,
            Variant::RetroFlix => 432000,
        }
    }

    /// `GetPagedRequests`.
    fn request(
        &self,
        c: &Criteria,
        caps: &Capabilities,
        imdb: Option<String>,
        season: Option<i32>,
        episode: Option<String>,
    ) -> Chain {
        let page_size = self.spec.page_size as i32;
        let mut p = Nvc::of(&[
            (
                "itemsPerPage",
                &page_size.min(c.limit.unwrap_or(page_size)).to_string(),
            ),
            ("sort", "torrent.createdAt"),
            ("direction", "desc"),
        ]);
        if let (Some(l), Some(o)) = (c.limit.filter(|l| *l > 0), c.offset.filter(|o| *o > 0)) {
            p.set("page", (o / l + 1).to_string());
        }
        match imdb.filter(|i| !i.trim().is_empty()) {
            Some(i) => p.set("imdbId", i),
            None => p.set("search", util::sanitized(c.search_term.as_deref())),
        }
        if let Some(s) = season {
            p.set("season", s.to_string());
        }
        if let Some(e) = episode {
            p.set("episode", e);
        }
        for cat in caps.categories.map_to_trackers(&c.categories) {
            p.add("categories[]", cat);
        }
        let url = format!("{}api/torrent?{}", self.base_url, p.query_string_multi());
        let mut r = util::indexer_request(&url, Some(ACCEPT_JSON));
        r.set_header("Authorization", Some(&format!("Bearer {}", self.api_key())));
        Chain::single(r)
    }
}

/// `CleanTitle`.
fn clean_title(title: &str) -> String {
    static REQUEST: util::Re = util::Re::new(|| util::regex(r"(?i)\[REQUEST(ED)?\]"));
    util::replace_all(&REQUEST, title, "")
        .trim_matches(|c| c == ' ' || c == '.')
        .to_string()
}

impl Site for SpeedApp {
    fn spec(&self) -> &Spec {
        self.spec
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn capabilities(&self) -> Capabilities {
        let mut caps = Capabilities {
            tv: params(&["q", "imdbId", "season", "ep"]),
            movie: params(&["q", "imdbId"]),
            music: params(&["q"]),
            book: params(&["q"]),
            ..Capabilities::default()
        };
        match self.variant {
            Variant::SpeedApp => map_all(
                &mut caps,
                &[
                    ("38", "Movies", "Movie Packs"),
                    ("10", "MoviesSD", "Movies: SD"),
                    ("35", "MoviesSD", "Movies: SD Ro"),
                    ("8", "MoviesHD", "Movies: HD"),
                    ("29", "MoviesHD", "Movies: HD Ro"),
                    ("7", "MoviesDVD", "Movies: DVD"),
                    ("2", "MoviesDVD", "Movies: DVD Ro"),
                    ("17", "MoviesBluRay", "Movies: BluRay"),
                    ("24", "MoviesBluRay", "Movies: BluRay Ro"),
                    ("59", "Movies", "Movies: Ro"),
                    ("57", "MoviesUHD", "Movies: 4K (2160p) Ro"),
                    ("61", "MoviesUHD", "Movies: 4K (2160p)"),
                    ("41", "TV", "TV Packs"),
                    ("66", "TV", "TV Packs Ro"),
                    ("45", "TVSD", "TV Episodes"),
                    ("46", "TVSD", "TV Episodes Ro"),
                    ("43", "TVHD", "TV Episodes HD"),
                    ("44", "TVHD", "TV Episodes HD Ro"),
                    ("60", "TV", "TV Ro"),
                    ("11", "PCGames", "Games: PC-ISO"),
                    ("52", "Console", "Games: Console"),
                    ("1", "PC0day", "Applications"),
                    ("14", "PC", "Applications: Linux"),
                    ("37", "PCMac", "Applications: Mac"),
                    ("19", "PCMobileOther", "Applications: Mobile"),
                    ("62", "TV", "TV Cartoons"),
                    ("3", "TVAnime", "TV Anime / Hentai"),
                    ("6", "BooksEBook", "E-books"),
                    ("5", "Audio", "Music"),
                    ("64", "AudioVideo", "Music Video"),
                    ("68", "AudioLossless", "Music Lossless"),
                    ("18", "Other", "Images"),
                    ("22", "TVSport", "TV Sports"),
                    ("58", "TVSport", "TV Sports Ro"),
                    ("9", "TVDocumentary", "TV Documentary"),
                    ("63", "TVDocumentary", "TV Documentary Ro"),
                    ("65", "Other", "Tutorial"),
                    ("67", "OtherMisc", "Miscellaneous"),
                    ("15", "XXX", "XXX Movies"),
                    ("47", "XXX", "XXX DVD"),
                    ("48", "XXX", "XXX HD"),
                    ("49", "XXXImageSet", "XXX Images"),
                    ("50", "XXX", "XXX Packs"),
                    ("51", "XXX", "XXX SD"),
                ],
            ),
            Variant::RetroFlix => map_all(
                &mut caps,
                &[
                    ("401", "Movies", "Movies"),
                    ("402", "TV", "TV Series"),
                    ("406", "AudioVideo", "Music Videos"),
                    ("407", "TVSport", "Sports"),
                    ("409", "Books", "Books"),
                    ("408", "Audio", "HQ Audio"),
                ],
            ),
        }
        caps
    }

    fn requests(&self, c: &Criteria, caps: &Capabilities) -> Chain {
        match c.kind {
            Kind::Movie => self.request(c, caps, c.full_imdb_id(), None, None),
            Kind::Tv => self.request(c, caps, c.full_imdb_id(), c.season, c.episode.clone()),
            _ => self.request(c, caps, None, None, None),
        }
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
        let json = util::json_of(&r.data).map_err(ParseError::Other)?;
        let rows = json
            .as_array()
            .ok_or_else(|| ParseError::Other("the answer is not a list of torrents".into()))?;
        let mut out = Vec::new();
        for t in rows {
            let url = util::text(t, "url");
            let seeders = util::int(t, "seeders");
            let category = util::prop(t, "category").map(|c| util::int(c, "id")).unwrap_or(0);
            let mut rel = Release::new(Protocol::Torrent);
            rel.guid = url.clone();
            rel.title = Some(clean_title(&util::text(t, "name").unwrap_or_default()));
            rel.description = util::text(t, "short_description");
            rel.size = Some(util::int(t, "size"));
            rel.imdb_id =
                crate::prowlarr::search::imdb_number(util::text(t, "imdb_id").as_deref()).unwrap_or(0) as i64;
            rel.download_url = Some(format!(
                "{}api/torrent/{}/download",
                self.base_url,
                util::int(t, "id")
            ));
            rel.poster_url = util::text(t, "poster");
            rel.info_url = url;
            rel.grabs = Some(util::int(t, "times_completed") as i32);
            rel.publish_date = util::json_date(t, "created_at");
            rel.categories = caps.categories.map_tracker_to_newznab(&category.to_string());
            // `float` read as single precision, as the model has it.
            let factor = |k: &str| util::float(t, k).map(|f| f as f32 as f64).or(Some(0.0));
            rel.torrent = Some(Torrent {
                seeders: Some(seeders as i32),
                peers: Some((util::int(t, "leechers") + seeders) as i32),
                minimum_ratio: Some(1.0),
                minimum_seed_time: Some(self.minimum_seed_time()),
                download_volume_factor: factor("download_volume_factor"),
                upload_volume_factor: factor("upload_volume_factor"),
                ..Torrent::default()
            });
            out.push(rel);
        }
        Ok(out)
    }

    fn cleanup(&self, releases: Vec<Release>, criteria: &Criteria) -> Vec<Release> {
        util::filter_by_query(releases, criteria)
    }

    fn login_needed(&self, r: &Response) -> bool {
        self.api_key().trim().is_empty() || r.status == 401
    }

    fn login(&self, state: &LoginState<'_>) -> Result<Login, ParseError> {
        match state.answers {
            [] => {
                self.saved.store(false, Ordering::SeqCst);
                let mut r = Request::new(Method::Post, format!("{}api/login", self.base_url));
                r.allow_auto_redirect = true;
                r.suppress_http_error = true;
                let body = format!(
                    "{{\"username\":{},\"password\":{}}}",
                    Value::String(self.email.clone()),
                    Value::String(self.password.clone())
                );
                r.body = Some(("application/json".into(), body.into_bytes()));
                r.set_header("Content-Type", Some("application/json"));
                Ok(Login::Send {
                    request: r,
                    auth: true,
                })
            }
            [.., last] => {
                if self.saved.load(Ordering::SeqCst) {
                    return Ok(Login::Done(None));
                }
                if !(200..=299).contains(&last.status) {
                    return Err(ParseError::Other(format!(
                        "HTTP request failed: [{}:{}] [POST] at [{}]",
                        last.status,
                        crate::indexers::reason_phrase(last.status),
                        crate::http::redact(&last.request.url)
                    )));
                }
                let parsed = util::json_of(&last.data).map_err(ParseError::Other)?;
                let token = util::text(&parsed, "token").unwrap_or_default();
                *self.api_key.lock().recover() = token.clone();
                self.saved.store(true, Ordering::SeqCst);
                let mut saved = serde_json::Map::new();
                saved.insert("apiKey".into(), json!(token));
                Ok(Login::Save(saved))
            }
        }
    }

    fn modify_request(&self, request: &mut Request, _cookies: Option<&[(String, String)]>) {
        request.set_header("Authorization", Some(&format!("Bearer {}", self.api_key())));
    }

    fn download_request(
        &self,
        link: &str,
        _cookies: Option<&[(String, String)]>,
    ) -> Result<Request, ParseError> {
        let mut r = Request::new(Method::Get, link);
        r.set_header("Authorization", Some(&format!("Bearer {}", self.api_key())));
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prowlarr::natives::std_cat;

    /// SpeedApp.io's lossless music forum maps to Audio/Lossless.
    #[test]
    fn speedapp_maps_its_lossless_music() {
        let site = site("SpeedApp", &serde_json::json!({})).expect("the class");
        let ids: Vec<i32> = site
            .capabilities()
            .categories
            .map_tracker_to_newznab("68")
            .iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(ids, [std_cat("AudioLossless").id, 100068]);
    }
}
