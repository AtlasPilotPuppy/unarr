//! MyAnonamouse (`Definitions/MyAnonamouse.cs`): a JSON search keyed by
//! the `mam_id` cookie, which the site renews on each answer; the user's
//! class (from `jsonLoad.php`, kept an hour) says whether VIP torrents are
//! freeleech.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::gazelle::status_name;
use super::util::{self, add_query_param, combine_path, Nvc, ACCEPT_JSON};
use super::{map_all, params, Chain, ParseError, Side, Site, Spec};
use crate::prowlarr::caps::Capabilities;
use crate::prowlarr::cardigann::http::{cookie_header_to_pairs, Method, Request, Response};
use crate::prowlarr::release::{Protocol, Release, Torrent};
use crate::prowlarr::search::{Criteria, Kind};
use crate::sync::Recover;

static SPEC: Spec = Spec {
    page_size: 100,
    supports_pagination: true,
    ..Spec::torrent("MyAnonamouse", &["https://www.myanonamouse.net/"])
};

/// The user class per settings (`_userClassCache`), an hour.
type UserClasses = HashMap<String, (Option<String>, Instant)>;
static USER_CLASS: Mutex<Option<UserClasses>> = Mutex::new(None);
const USER_CLASS_TTL: Duration = Duration::from_secs(3600);

pub struct MyAnonamouse {
    base_url: String,
    /// The settings as stored, the key of the user class.
    key: String,
    mam_id: String,
    search_type: i64,
    in_description: bool,
    in_series: bool,
    in_filenames: bool,
    languages: Vec<i64>,
    freeleech_wedge: bool,
}

pub fn site(implementation: &str, settings: &Value) -> Option<Box<dyn Site>> {
    if implementation != "MyAnonamouse" {
        return None;
    }
    let b = |k: &str| settings[k].as_bool().unwrap_or(false);
    Some(Box::new(MyAnonamouse {
        base_url: super::base_url_of(&SPEC, settings),
        key: settings.to_string(),
        mam_id: settings["mamId"].as_str().unwrap_or("").to_string(),
        search_type: settings["searchType"].as_i64().unwrap_or(0),
        in_description: b("searchInDescription"),
        in_series: b("searchInSeries"),
        in_filenames: b("searchInFilenames"),
        languages: settings["searchLanguages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .collect(),
        freeleech_wedge: b("useFreeleechWedge"),
    }))
}

fn cached_class(key: &str) -> Option<Option<String>> {
    let guard = USER_CLASS.lock().recover();
    let (class, at) = guard.as_ref()?.get(key)?;
    (at.elapsed() < USER_CLASS_TTL).then(|| class.clone())
}

impl MyAnonamouse {
    /// `GetPagedRequests`.
    fn pageable(&self, c: &Criteria, caps: &Capabilities) -> Vec<Request> {
        static NON_WORD: util::Re = util::Re::new(|| util::regex(r"(?i)[^\w]+"));
        let term = util::replace_all(&NON_WORD, &util::sanitized(c.search_term.as_deref()), " ")
            .trim()
            .to_string();
        if util::is_set(&c.search_term) && term.trim().is_empty() {
            return Vec::new();
        }
        let search_type = match self.search_type {
            1 => "active",
            2 => "fl",
            3 => "fl-VIP",
            4 => "VIP",
            5 => "nVIP",
            _ => "all",
        };
        let mut p = Nvc::new();
        p.add("tor[text]", term);
        p.add("tor[searchType]", search_type);
        p.add("tor[srchIn][title]", "true");
        p.add("tor[srchIn][author]", "true");
        p.add("tor[srchIn][narrator]", "true");
        p.add("tor[searchIn]", "torrents");
        p.add("tor[sortType]", "default");
        p.add(
            "tor[startNumber]",
            c.offset.map(|o| o.to_string()).unwrap_or_else(|| "0".into()),
        );
        p.add(
            "perpage",
            c.limit.map(|l| l.to_string()).unwrap_or_else(|| "100".into()),
        );
        p.add("thumbnails", "1");
        p.add("description", "1");
        if self.in_description {
            p.set("tor[srchIn][description]", "true");
        }
        if self.in_series {
            p.set("tor[srchIn][series]", "true");
        }
        if self.in_filenames {
            p.set("tor[srchIn][filenames]", "true");
        }
        for (i, l) in self.languages.iter().enumerate() {
            p.set(&format!("tor[browse_lang][{i}]"), l.to_string());
        }
        let mut cats: Vec<String> = Vec::new();
        for cat in caps.categories.map_to_trackers(&c.categories) {
            if !cats.contains(&cat) {
                cats.push(cat);
            }
        }
        for (i, cat) in cats.iter().enumerate() {
            p.set(&format!("tor[cat][{i}]"), cat.clone());
        }
        if let Some(min) = c.min_size.filter(|s| *s > 0) {
            p.set("tor[minSize]", min.to_string());
        }
        if let Some(max) = c.max_size.filter(|s| *s > 0) {
            p.set("tor[maxSize]", max.to_string());
        }
        if c.min_size.is_some_and(|s| s > 0) || c.max_size.is_some_and(|s| s > 0) {
            p.set("tor[unit]", "1");
        }
        let url = format!(
            "{}tor/js/loadSearchJSONbasic.php?{}",
            self.base_url,
            p.query_string()
        );
        vec![util::indexer_request(&url, Some(ACCEPT_JSON))]
    }

    /// The answer's JSON when the parser will read releases from it (and
    /// so ask for the user's class).
    fn readable(r: &Response) -> Option<Value> {
        if r.status != 200 || !r.content_type().unwrap_or("").contains(ACCEPT_JSON) {
            return None;
        }
        let json = util::json_of(&r.data).ok()?;
        if util::text(&json, "error")
            .is_some_and(|e| e.to_lowercase().starts_with("nothing returned, out of"))
        {
            return None;
        }
        util::prop(&json, "data")?;
        Some(json)
    }

    /// `GetDownloadUrl`.
    fn download_url(&self, id: i64, can_use_token: bool) -> String {
        let mut u = add_query_param(
            &combine_path(&self.base_url, "/tor/download.php"),
            "tid",
            &id.to_string(),
        );
        if self.freeleech_wedge && can_use_token {
            u = add_query_param(&u, "fl", "1");
        }
        u
    }
}

impl Site for MyAnonamouse {
    fn spec(&self) -> &Spec {
        &SPEC
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn capabilities(&self) -> Capabilities {
        let mut caps = Capabilities {
            book: params(&["q"]),
            ..Capabilities::default()
        };
        map_all(
            &mut caps,
            &[
                ("13", "AudioAudiobook", "AudioBooks"),
                ("14", "BooksEBook", "E-Books"),
                ("15", "AudioAudiobook", "Musicology"),
                ("16", "AudioAudiobook", "Radio"),
                ("39", "AudioAudiobook", "Audiobooks - Action/Adventure"),
                ("49", "AudioAudiobook", "Audiobooks - Art"),
                ("50", "AudioAudiobook", "Audiobooks - Biographical"),
                ("83", "AudioAudiobook", "Audiobooks - Business"),
                ("51", "AudioAudiobook", "Audiobooks - Computer/Internet"),
                ("97", "AudioAudiobook", "Audiobooks - Crafts"),
                ("40", "AudioAudiobook", "Audiobooks - Crime/Thriller"),
                ("41", "AudioAudiobook", "Audiobooks - Fantasy"),
                ("106", "AudioAudiobook", "Audiobooks - Food"),
                ("42", "AudioAudiobook", "Audiobooks - General Fiction"),
                ("52", "AudioAudiobook", "Audiobooks - General Non-Fic"),
                ("98", "AudioAudiobook", "Audiobooks - Historical Fiction"),
                ("54", "AudioAudiobook", "Audiobooks - History"),
                ("55", "AudioAudiobook", "Audiobooks - Home/Garden"),
                ("43", "AudioAudiobook", "Audiobooks - Horror"),
                ("99", "AudioAudiobook", "Audiobooks - Humor"),
                ("84", "AudioAudiobook", "Audiobooks - Instructional"),
                ("44", "AudioAudiobook", "Audiobooks - Juvenile"),
                ("56", "AudioAudiobook", "Audiobooks - Language"),
                ("45", "AudioAudiobook", "Audiobooks - Literary Classics"),
                ("57", "AudioAudiobook", "Audiobooks - Math/Science/Tech"),
                ("85", "AudioAudiobook", "Audiobooks - Medical"),
                ("87", "AudioAudiobook", "Audiobooks - Mystery"),
                ("119", "AudioAudiobook", "Audiobooks - Nature"),
                ("88", "AudioAudiobook", "Audiobooks - Philosophy"),
                ("58", "AudioAudiobook", "Audiobooks - Pol/Soc/Relig"),
                ("59", "AudioAudiobook", "Audiobooks - Recreation"),
                ("46", "AudioAudiobook", "Audiobooks - Romance"),
                ("47", "AudioAudiobook", "Audiobooks - Science Fiction"),
                ("53", "AudioAudiobook", "Audiobooks - Self-Help"),
                ("89", "AudioAudiobook", "Audiobooks - Travel/Adventure"),
                ("100", "AudioAudiobook", "Audiobooks - True Crime"),
                ("108", "AudioAudiobook", "Audiobooks - Urban Fantasy"),
                ("48", "AudioAudiobook", "Audiobooks - Western"),
                ("111", "AudioAudiobook", "Audiobooks - Young Adult"),
                ("60", "BooksEBook", "Ebooks - Action/Adventure"),
                ("71", "BooksEBook", "Ebooks - Art"),
                ("72", "BooksEBook", "Ebooks - Biographical"),
                ("90", "BooksEBook", "Ebooks - Business"),
                ("61", "BooksComics", "Ebooks - Comics/Graphic novels"),
                ("73", "BooksEBook", "Ebooks - Computer/Internet"),
                ("101", "BooksEBook", "Ebooks - Crafts"),
                ("62", "BooksEBook", "Ebooks - Crime/Thriller"),
                ("63", "BooksEBook", "Ebooks - Fantasy"),
                ("107", "BooksEBook", "Ebooks - Food"),
                ("64", "BooksEBook", "Ebooks - General Fiction"),
                ("74", "BooksEBook", "Ebooks - General Non-Fiction"),
                ("102", "BooksEBook", "Ebooks - Historical Fiction"),
                ("76", "BooksEBook", "Ebooks - History"),
                ("77", "BooksEBook", "Ebooks - Home/Garden"),
                ("65", "BooksEBook", "Ebooks - Horror"),
                ("103", "BooksEBook", "Ebooks - Humor"),
                ("115", "BooksEBook", "Ebooks - Illusion/Magic"),
                ("91", "BooksEBook", "Ebooks - Instructional"),
                ("66", "BooksEBook", "Ebooks - Juvenile"),
                ("78", "BooksEBook", "Ebooks - Language"),
                ("67", "BooksEBook", "Ebooks - Literary Classics"),
                ("79", "BooksMags", "Ebooks - Magazines/Newspapers"),
                ("80", "BooksTechnical", "Ebooks - Math/Science/Tech"),
                ("92", "BooksEBook", "Ebooks - Medical"),
                ("118", "BooksEBook", "Ebooks - Mixed Collections"),
                ("94", "BooksEBook", "Ebooks - Mystery"),
                ("120", "BooksEBook", "Ebooks - Nature"),
                ("95", "BooksEBook", "Ebooks - Philosophy"),
                ("81", "BooksEBook", "Ebooks - Pol/Soc/Relig"),
                ("82", "BooksEBook", "Ebooks - Recreation"),
                ("68", "BooksEBook", "Ebooks - Romance"),
                ("69", "BooksEBook", "Ebooks - Science Fiction"),
                ("75", "BooksEBook", "Ebooks - Self-Help"),
                ("96", "BooksEBook", "Ebooks - Travel/Adventure"),
                ("104", "BooksEBook", "Ebooks - True Crime"),
                ("109", "BooksEBook", "Ebooks - Urban Fantasy"),
                ("70", "BooksEBook", "Ebooks - Western"),
                ("112", "BooksEBook", "Ebooks - Young Adult"),
                ("19", "AudioAudiobook", "Guitar/Bass Tabs"),
                ("20", "AudioAudiobook", "Individual Sheet"),
                ("24", "AudioAudiobook", "Individual Sheet MP3"),
                ("126", "AudioAudiobook", "Instructional Book with Video"),
                ("22", "AudioAudiobook", "Instructional Media - Music"),
                ("113", "AudioAudiobook", "Lick Library - LTP/Jam With"),
                ("114", "AudioAudiobook", "Lick Library - Techniques/QL"),
                ("17", "AudioAudiobook", "Music - Complete Editions"),
                ("26", "AudioAudiobook", "Music Book"),
                ("27", "AudioAudiobook", "Music Book MP3"),
                ("30", "AudioAudiobook", "Sheet Collection"),
                ("31", "AudioAudiobook", "Sheet Collection MP3"),
                ("127", "AudioAudiobook", "Radio -  Comedy"),
                ("130", "AudioAudiobook", "Radio - Drama"),
                ("128", "AudioAudiobook", "Radio - Factual/Documentary"),
                ("132", "AudioAudiobook", "Radio - Reading"),
            ],
        );
        caps
    }

    fn requests(&self, c: &Criteria, caps: &Capabilities) -> Chain {
        let mut chain = Chain::default();
        if matches!(c.kind, Kind::Book | Kind::Basic) {
            chain.add(self.pageable(c, caps));
        }
        chain
    }

    fn parse(&self, r: &Response, caps: &Capabilities, side: &mut Side) -> Result<Vec<Release>, ParseError> {
        self.parse_with(r, caps, side, None)
    }

    fn lookup(&self, r: &Response) -> Option<Request> {
        Self::readable(r)?;
        if cached_class(&self.key).is_some() {
            return None;
        }
        let url = combine_path(self.base_url.trim_matches('/'), "/jsonLoad.php");
        let mut request = Request::new(Method::Get, url);
        request.set_header("Accept", Some(ACCEPT_JSON));
        request.set_cookies(&r.cookies);
        Some(request)
    }

    fn parse_with(
        &self,
        r: &Response,
        caps: &Capabilities,
        side: &mut Side,
        looked_up: Option<&Response>,
    ) -> Result<Vec<Release>, ParseError> {
        if r.status == 403 {
            return Err(ParseError::Auth(
                "[403 Forbidden] - mam_id expired or invalid".into(),
            ));
        }
        if r.status != 200 {
            side.forget_cookies = true;
            return Err(ParseError::Indexer(format!(
                "Unexpected response status {} code from indexer request",
                status_name(r.status)
            )));
        }
        let content_type = r.content_type().unwrap_or("");
        if !content_type.contains(ACCEPT_JSON) {
            side.forget_cookies = true;
            return Err(ParseError::Indexer(format!(
                "Unexpected response header {content_type} from indexer request, expected {ACCEPT_JSON}"
            )));
        }
        let json = util::json_of(&r.data).map_err(ParseError::Other)?;
        if util::text(&json, "error")
            .is_some_and(|e| e.to_lowercase().starts_with("nothing returned, out of"))
        {
            return Ok(Vec::new());
        }
        let Some(data) = util::prop(&json, "data").and_then(Value::as_array) else {
            return Err(ParseError::Indexer(format!(
                "Unexpected response content from indexer request: {}",
                util::text(&json, "message").unwrap_or_else(|| "Check the logs for more information.".into())
            )));
        };
        // `HasUserVip`: the class the lookup brought, or the one kept.
        let class = match looked_up {
            Some(answer) => {
                let user = util::json_of(&answer.data).map_err(ParseError::Other)?;
                let class = util::text(&user, "classname").map(|c| c.trim().to_string());
                let mut guard = USER_CLASS.lock().recover();
                guard
                    .get_or_insert_with(HashMap::new)
                    .insert(self.key.clone(), (class.clone(), Instant::now()));
                class
            }
            None => cached_class(&self.key).flatten(),
        };
        let has_vip =
            class.is_some_and(|c| c.eq_ignore_ascii_case("VIP") || c.eq_ignore_ascii_case("Elite VIP"));
        let mut out = Vec::new();
        for item in data {
            let id = util::int(item, "id");
            let mut release = Release::new(Protocol::Torrent);
            let mut title = util::text(item, "title").unwrap_or_default();
            release.description = util::text(item, "description");
            release.book_title = Some(title.clone());
            if let Some(info) = util::text(item, "author_info").filter(|a| !a.trim().is_empty()) {
                let authors = util::ordered_strings(&info)
                    .ok_or_else(|| ParseError::Other(format!("'{info}' is not a dictionary of strings")))?;
                let author = authors
                    .iter()
                    .take(5)
                    .map(|(_, v)| util::html_decode(v))
                    .collect::<Vec<_>>()
                    .join(", ");
                if !author.trim().is_empty() {
                    title.push_str(&format!(" by {author}"));
                    release.author = Some(author);
                }
            }
            let mut flags = Vec::new();
            if let Some(l) = util::text(item, "lang_code").filter(|l| !l.is_empty()) {
                flags.push(l);
            }
            if let Some(f) = util::text(item, "filetype").filter(|f| !f.is_empty()) {
                flags.push(f.to_uppercase());
            }
            if !flags.is_empty() {
                title.push_str(&format!(" [{}]", flags.join(" / ")));
            }
            if util::flag(item, "vip") {
                title.push_str(" [VIP]");
            }
            release.title = Some(title);
            let free = util::flag(item, "free")
                || util::flag(item, "personal_freeleech")
                || (has_vip && util::flag(item, "fl_vip"));
            release.download_url = Some(self.download_url(id, !free));
            let info_url = format!("{}t/{id}", self.base_url);
            release.info_url = Some(info_url.clone());
            release.guid = Some(info_url);
            release.categories = caps
                .categories
                .map_tracker_to_newznab(&util::int(item, "category").to_string());
            let added = util::text(item, "added").unwrap_or_default();
            release.publish_date = Some(
                chrono::NaiveDateTime::parse_from_str(&added, "%Y-%m-%d %H:%M:%S")
                    .map_err(|_| {
                        ParseError::Other(format!(
                            "String '{added}' was not recognized as a valid DateTime."
                        ))
                    })?
                    .and_utc(),
            );
            release.grabs = Some(util::int(item, "times_completed") as i32);
            release.files = Some(util::int(item, "numfiles") as i32);
            let seeders = util::int(item, "seeders");
            release.size = Some(
                crate::prowlarr::cardigann::parseutil::get_bytes(
                    &util::text(item, "size").unwrap_or_default(),
                )
                .map_err(ParseError::Other)?,
            );
            release.torrent = Some(Torrent {
                seeders: Some(seeders as i32),
                peers: Some((util::int(item, "leechers") + seeders) as i32),
                download_volume_factor: Some(if free { 0.0 } else { 1.0 }),
                upload_volume_factor: Some(1.0),
                minimum_ratio: Some(1.0),
                minimum_seed_time: Some(259200),
                ..Torrent::default()
            });
            out.push(release);
        }
        side.set_cookies = Some((r.cookies.clone(), chrono::Duration::days(30)));
        Ok(out)
    }

    fn login_needed(&self, response: &Response) -> bool {
        response.status == 401
    }

    fn cookies(&self, stored: Option<Vec<(String, String)>>) -> Option<Vec<(String, String)>> {
        if let Some(c) = &stored {
            if c.iter().any(|(k, v)| k == "mam_id" && !v.trim().is_empty()) {
                return stored;
            }
        }
        Some(cookie_header_to_pairs(&format!("mam_id={}", self.mam_id)))
    }

    fn clears_cookies_on_test(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_url(c: &Criteria) -> String {
        let site = site("MyAnonamouse", &serde_json::json!({"mamId": "x"})).expect("the class");
        let caps = site.capabilities();
        site.requests(c, &caps).tiers[0][0][0].url.clone()
    }

    /// A search without categories names none (the original sent
    /// `tor[cat][]=0` until 3.2); one with categories names each.
    #[test]
    fn a_search_names_only_the_categories_it_asks_for() {
        let none = first_url(&Criteria {
            search_term: Some("Hail".into()),
            ..Criteria::default()
        });
        assert!(
            !none.contains("tor[cat]") && !none.contains("tor%5Bcat%5D"),
            "{none}"
        );
        let books = first_url(&Criteria {
            search_term: Some("Hail".into()),
            categories: vec![7020],
            ..Criteria::default()
        });
        assert!(
            books.contains("tor[cat][0]=") || books.contains("tor%5Bcat%5D%5B0%5D="),
            "{books}"
        );
    }

    /// The site's VIP and freeleech flags are numbers now, which the
    /// original reads since 3.2; Unarr reads a number or a boolean.
    #[test]
    fn the_flags_are_read_as_numbers() {
        let item = serde_json::json!({"vip": 1, "free": 0, "personal_freeleech": 2, "fl_vip": false});
        assert!(util::flag(&item, "vip"));
        assert!(!util::flag(&item, "free"));
        assert!(util::flag(&item, "personal_freeleech"));
        assert!(!util::flag(&item, "fl_vip"));
    }
}
