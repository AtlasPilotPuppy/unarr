//! A search as Prowlarr takes it: the Newznab request a client sends
//! (`NewznabRequest`, with `QueryToParams`), the criteria made of it
//! (`SearchCriteriaBase` and its five kinds), and the request a Newznab or
//! Torznab indexer is sent for them (`NewznabRequestGenerator`).

use super::caps::Capabilities;
use super::protection::url_encode;

/// `NewznabRequest`: the query of `/{id}/api`, bound as ASP.NET binds it
/// (names in any case; a number that does not read is left out).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewznabRequest {
    pub t: Option<String>,
    pub q: Option<String>,
    pub cat: Option<String>,
    pub imdbid: Option<String>,
    pub tmdbid: Option<i32>,
    pub limit: Option<i32>,
    pub offset: Option<i32>,
    pub minage: Option<i32>,
    pub maxage: Option<i32>,
    pub minsize: Option<i64>,
    pub maxsize: Option<i64>,
    pub rid: Option<i32>,
    pub tvmazeid: Option<i32>,
    pub traktid: Option<i32>,
    pub tvdbid: Option<i32>,
    pub doubanid: Option<i32>,
    pub season: Option<i32>,
    pub ep: Option<String>,
    pub album: Option<String>,
    pub artist: Option<String>,
    pub label: Option<String>,
    pub track: Option<String>,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub author: Option<String>,
    pub title: Option<String>,
    pub publisher: Option<String>,
    pub source: String,
    pub host: String,
    pub server: String,
}

impl NewznabRequest {
    /// From the query's pairs, already decoded.
    pub fn from_pairs(pairs: &[(String, String)]) -> NewznabRequest {
        let get = |name: &str| {
            pairs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone())
        };
        let int = |name: &str| get(name).and_then(|v| v.trim().parse::<i32>().ok());
        let long = |name: &str| get(name).and_then(|v| v.trim().parse::<i64>().ok());
        NewznabRequest {
            t: get("t"),
            q: get("q"),
            cat: get("cat"),
            imdbid: get("imdbid"),
            tmdbid: int("tmdbid"),
            limit: int("limit"),
            offset: int("offset"),
            minage: int("minage"),
            maxage: int("maxage"),
            minsize: long("minsize"),
            maxsize: long("maxsize"),
            rid: int("rid"),
            tvmazeid: int("tvmazeid"),
            traktid: int("traktid"),
            tvdbid: int("tvdbid"),
            doubanid: int("doubanid"),
            season: int("season"),
            ep: get("ep"),
            album: get("album"),
            artist: get("artist"),
            label: get("label"),
            track: get("track"),
            year: int("year"),
            genre: get("genre"),
            author: get("author"),
            title: get("title"),
            publisher: get("publisher"),
            ..NewznabRequest::default()
        }
    }

    /// `QueryToParams`: the `{key:value}` tokens of the query of Prowlarr's
    /// own search, taken out of it and into the request's fields.
    pub fn query_to_params(&mut self) {
        let Some(q) = self.q.clone().filter(|q| !q.trim().is_empty()) else {
            return;
        };
        let keys: &[&str] = match self.t.as_deref() {
            Some("tvsearch") => &[
                "imdbid", "rid", "tvdbid", "tmdbid", "tvmazeid", "doubanid", "season", "episode", "year",
                "genre",
            ],
            Some("movie") => &["imdbid", "doubanid", "tmdbid", "traktid", "year", "genre"],
            Some("music") => &["artist", "album", "track", "label", "year", "genre"],
            Some("book") => &["author", "publisher", "title", "year", "genre"],
            _ => return,
        };
        let mut rest = q.clone();
        for (whole, key, value) in tokens(&q, keys) {
            let int = || value.trim().parse::<i32>().ok();
            match key.as_str() {
                "tvdbid" => self.tvdbid = int(),
                "tmdbid" => self.tmdbid = int(),
                "tvmazeid" => self.tvmazeid = int(),
                "doubanid" => self.doubanid = int(),
                "rid" => self.rid = int(),
                "traktid" => self.traktid = int(),
                "season" => self.season = int(),
                "year" => self.year = int(),
                "imdbid" => self.imdbid = Some(value.clone()),
                "episode" => self.ep = Some(value.clone()),
                "genre" => self.genre = Some(value.clone()),
                "artist" => self.artist = Some(value.clone()),
                "album" => self.album = Some(value.clone()),
                "track" => self.track = Some(value.clone()),
                "label" => self.label = Some(value.clone()),
                "author" => self.author = Some(value.clone()),
                "title" => self.title = Some(value.clone()),
                "publisher" => self.publisher = Some(value.clone()),
                _ => {}
            }
            rest = rest.replace(&whole, "");
            // Only TV leaves the query untrimmed.
            if self.t.as_deref() != Some("tvsearch") {
                rest = rest.trim().to_string();
            }
        }
        self.q = Some(rest);
    }
}

/// The `{key:value}` tokens of a query for the keys given, case ignored:
/// the whole token, the key in lower case and the value.
fn tokens(q: &str, keys: &[&str]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    let bytes = q.as_bytes();
    while let Some(start) = q[i..].find('{').map(|s| s + i) {
        let inner_start = start + 1;
        // The value runs to the next `{` or `}`: `[^{]+` then `}`.
        let Some(colon) = q[inner_start..].find(':').map(|c| c + inner_start) else {
            break;
        };
        let key = q[inner_start..colon].to_lowercase();
        let close = q[colon + 1..].find(['{', '}']).map(|c| c + colon + 1);
        match close {
            Some(end) if bytes[end] == b'}' && end > colon + 1 && keys.contains(&key.as_str()) => {
                out.push((q[start..=end].to_string(), key, q[colon + 1..end].to_string()));
                i = end + 1;
            }
            _ => i = start + 1,
        }
        if i >= q.len() {
            break;
        }
    }
    out
}

/// The kind of a search, with what only it carries.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Kind {
    #[default]
    Basic,
    Tv,
    Movie,
    Music,
    Book,
}

/// `SearchCriteriaBase` with the fields of every kind.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Criteria {
    pub kind: Kind,
    pub interactive: bool,
    /// An application's interactive search, as its header said
    /// ([`crate::indexers::INTERACTIVE_HEADER`]): its releases are those
    /// of any application's search (`interactive` stays false), its
    /// requests wait as briefly as Prowlarr's own interactive search's
    /// ([`Criteria::short_timeout`]).
    pub app_interactive: bool,
    pub indexer_ids: Vec<i64>,
    pub search_term: Option<String>,
    pub categories: Vec<i32>,
    pub search_type: String,
    pub limit: Option<i32>,
    pub offset: Option<i32>,
    pub min_age: Option<i32>,
    pub max_age: Option<i32>,
    pub min_size: Option<i64>,
    pub max_size: Option<i64>,
    pub source: String,
    pub host: String,
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<i32>,
    pub trakt_id: Option<i32>,
    pub douban_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub rid: Option<i32>,
    pub tvmaze_id: Option<i32>,
    pub season: Option<i32>,
    pub episode: Option<String>,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub label: Option<String>,
    pub track: Option<String>,
    pub author: Option<String>,
    pub title: Option<String>,
    pub publisher: Option<String>,
}

fn set(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|v| !v.trim().is_empty())
}

/// `ParseUtil.GetImdbId`: `tt` optional, one to eight digits.
pub fn imdb_number(value: Option<&str>) -> Option<i32> {
    let v = value?;
    let digits = v.strip_prefix("tt").unwrap_or(v);
    if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

impl Criteria {
    /// Someone waits for this search: Prowlarr's own interactive search,
    /// or an application's. Its indexers' requests get the short timeout
    /// (`Service::set_interactive_timeout`), a request that times out is
    /// asked once more, and an indexer that does not answer then is left
    /// out of this search rather than holding up the others' releases.
    pub fn short_timeout(&self) -> bool {
        self.interactive || self.app_interactive
    }

    /// `ReleaseSearchService.Search`: the criteria of a request, by `t`.
    pub fn from_request(request: &NewznabRequest, indexer_ids: Vec<i64>, interactive: bool) -> Criteria {
        let kind = match request.t.as_deref() {
            Some("movie") => Kind::Movie,
            Some("music") => Kind::Music,
            Some("tvsearch") => Kind::Tv,
            Some("book") => Kind::Book,
            _ => Kind::Basic,
        };
        let mut c = Criteria {
            kind: kind.clone(),
            interactive,
            indexer_ids,
            categories: request
                .cat
                .as_deref()
                .map(|cats| {
                    cats.split(',')
                        .filter(|s| !s.trim().is_empty())
                        .filter_map(|s| s.trim().parse().ok())
                        .collect()
                })
                .unwrap_or_default(),
            search_term: request.q.as_ref().map(|q| q.trim().to_string()),
            search_type: request.t.clone().unwrap_or_default(),
            limit: request.limit,
            offset: request.offset,
            min_age: request.minage,
            max_age: request.maxage,
            min_size: request.minsize,
            max_size: request.maxsize,
            source: request.source.clone(),
            host: request.host.clone(),
            ..Criteria::default()
        };
        let imdb = || imdb_number(request.imdbid.as_deref()).map(|n| format!("{n:07}"));
        match kind {
            Kind::Movie => {
                c.imdb_id = imdb();
                c.tmdb_id = request.tmdbid;
                c.trakt_id = request.traktid;
                c.douban_id = request.doubanid;
                c.year = request.year;
                c.genre = request.genre.clone();
            }
            Kind::Music => {
                c.artist = request.artist.clone();
                c.album = request.album.clone();
                c.label = request.label.clone();
                c.genre = request.genre.clone();
                c.track = request.track.clone();
                c.year = request.year;
            }
            Kind::Tv => {
                c.imdb_id = imdb();
                c.season = request.season;
                c.episode = request.ep.clone();
                c.tvdb_id = request.tvdbid;
                c.trakt_id = request.traktid;
                c.tmdb_id = request.tmdbid;
                c.douban_id = request.doubanid;
                c.rid = request.rid;
                c.tvmaze_id = request.tvmazeid;
                c.year = request.year;
                c.genre = request.genre.clone();
            }
            Kind::Book => {
                c.author = request.author.clone();
                c.title = request.title.clone();
                c.publisher = request.publisher.clone();
                c.year = request.year;
                c.genre = request.genre.clone();
            }
            Kind::Basic => {}
        }
        c
    }

    /// `IsIdSearch`.
    pub fn is_id_search(&self) -> bool {
        match self.kind {
            Kind::Basic => false,
            Kind::Tv => {
                set(&self.imdb_id)
                    || self.tvdb_id.is_some()
                    || self.rid.is_some()
                    || self.trakt_id.is_some()
                    || self.tvmaze_id.is_some()
                    || self.tmdb_id.is_some()
                    || self.douban_id.is_some()
            }
            Kind::Movie => {
                set(&self.imdb_id)
                    || set(&self.genre)
                    || self.tmdb_id.is_some()
                    || self.trakt_id.is_some()
                    || self.douban_id.is_some()
                    || self.year.is_some()
            }
            Kind::Music => {
                set(&self.album)
                    || set(&self.artist)
                    || set(&self.label)
                    || set(&self.genre)
                    || set(&self.track)
                    || self.year.is_some()
            }
            Kind::Book => {
                set(&self.author)
                    || set(&self.title)
                    || set(&self.publisher)
                    || set(&self.genre)
                    || self.year.is_some()
            }
        }
    }

    /// `IsRssSearch`: no query and no id.
    pub fn is_rss(&self) -> bool {
        !set(&self.search_term) && !self.is_id_search()
    }

    /// `FullImdbId`: `tt` and seven digits at least.
    pub fn full_imdb_id(&self) -> Option<String> {
        match imdb_number(self.imdb_id.as_deref()) {
            Some(n) if n != 0 => Some(format!("tt{n:07}")),
            _ => None,
        }
    }

    /// The capability checks of `HttpIndexerBase.Fetch`: a search with a
    /// parameter the indexer does not take is not sent at all.
    pub fn unsupported_by(&self, caps: &Capabilities) -> bool {
        match self.kind {
            Kind::Basic => false,
            Kind::Movie => {
                (set(&self.imdb_id) && !caps.movie_has("imdbId"))
                    || (self.tmdb_id.is_some() && !caps.movie_has("tmdbId"))
                    || (self.trakt_id.is_some() && !caps.movie_has("traktId"))
                    || (self.douban_id.is_some() && !caps.movie_has("doubanId"))
                    || (set(&self.genre) && !caps.movie_has("genre"))
                    || (self.year.is_some() && !caps.movie_has("year"))
            }
            Kind::Music => {
                (set(&self.album) && !caps.music_has("album"))
                    || (set(&self.artist) && !caps.music_has("artist"))
                    || (set(&self.label) && !caps.music_has("label"))
                    || (set(&self.track) && !caps.music_has("track"))
                    || (set(&self.genre) && !caps.music_has("genre"))
                    || (self.year.is_some() && !caps.music_has("year"))
            }
            Kind::Tv => {
                (set(&self.imdb_id) && !caps.tv_has("imdbId"))
                    || (self.tvdb_id.is_some() && !caps.tv_has("tvdbId"))
                    || (self.rid.is_some() && !caps.tv_has("rId"))
                    || (self.tvmaze_id.is_some() && !caps.tv_has("tvMazeId"))
                    || (self.trakt_id.is_some() && !caps.tv_has("traktId"))
                    || (self.tmdb_id.is_some() && !caps.tv_has("tmdbId"))
                    || (self.douban_id.is_some() && !caps.tv_has("doubanId"))
                    || (set(&self.genre) && !caps.tv_has("genre"))
                    || (self.year.is_some() && !caps.tv_has("year"))
            }
            Kind::Book => {
                (set(&self.title) && !caps.book_has("title"))
                    || (set(&self.author) && !caps.book_has("author"))
                    || (set(&self.publisher) && !caps.book_has("publisher"))
                    || (set(&self.genre) && !caps.book_has("genre"))
                    || (self.year.is_some() && !caps.book_has("year"))
            }
        }
    }

    /// The history row's fields of the kind (`HistoryService.HandleAsync`
    /// for `IndexerQueryEvent`), in the original's order; the empty ones
    /// are left out there.
    pub fn history_fields(&self) -> Vec<(&'static str, Option<String>)> {
        let n = |v: Option<i32>| v.map(|v| v.to_string());
        let mut out: Vec<(&'static str, Option<String>)> = match self.kind {
            Kind::Movie => vec![
                ("imdbId", self.full_imdb_id()),
                ("tmdbId", n(self.tmdb_id)),
                ("traktId", n(self.trakt_id)),
                ("year", n(self.year)),
                ("genre", self.genre.clone()),
            ],
            Kind::Tv => vec![
                ("imdbId", self.full_imdb_id()),
                ("tvdbId", n(self.tvdb_id)),
                ("tmdbId", n(self.tmdb_id)),
                ("traktId", n(self.trakt_id)),
                ("rId", n(self.rid)),
                ("tvMazeId", n(self.tvmaze_id)),
                ("season", n(self.season)),
                ("episode", self.episode.clone()),
                ("year", n(self.year)),
                ("genre", self.genre.clone()),
            ],
            Kind::Music => vec![
                ("artist", self.artist.clone()),
                ("album", self.album.clone()),
                ("track", self.track.clone()),
                ("label", self.label.clone()),
                ("year", n(self.year)),
                ("genre", self.genre.clone()),
            ],
            Kind::Book => vec![
                ("author", self.author.clone()),
                ("title", self.title.clone()),
                ("publisher", self.publisher.clone()),
                ("year", n(self.year)),
                ("genre", self.genre.clone()),
            ],
            Kind::Basic => Vec::new(),
        };
        out.push(("limit", n(self.limit)));
        out.push(("offset", n(self.offset)));
        out
    }
}

/// A Newznab or Torznab indexer's settings, as its request generator reads
/// them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NabSettings {
    pub base_url: String,
    pub api_path: String,
    pub api_key: Option<String>,
    pub additional_parameters: Option<String>,
}

impl NabSettings {
    pub fn from_value(v: &serde_json::Value) -> NabSettings {
        let s = |k: &str| v[k].as_str().map(str::to_string);
        NabSettings {
            base_url: s("baseUrl").unwrap_or_default(),
            api_path: s("apiPath").unwrap_or_else(|| "/api".into()),
            api_key: s("apiKey").filter(|k| !k.trim().is_empty()),
            additional_parameters: s("additionalParameters").filter(|k| !k.trim().is_empty()),
        }
    }

    /// `{BaseUrl}{ApiPath}`, each without its trailing slashes.
    pub fn api_url(&self) -> String {
        format!(
            "{}{}",
            self.base_url.trim_end_matches('/'),
            self.api_path.trim_end_matches('/')
        )
    }

    /// `NewznabCapabilitiesProvider.FetchCapabilities`'s URL.
    pub fn caps_url(&self) -> String {
        let mut url = format!("{}?t=caps", self.api_url());
        if let Some(key) = &self.api_key {
            url.push_str("&apikey=");
            url.push_str(key);
        }
        url
    }
}

/// `NewznabRequestGenerator.GetSearchRequests`: the URL an indexer is
/// asked, and the search type it asks for (`search` when no id parameter
/// applies, as the original rewrites it).
pub fn request_url(settings: &NabSettings, caps: &Capabilities, c: &Criteria) -> (String, String) {
    let mut params: Vec<(&str, String)> = Vec::new();
    let put = |params: &mut Vec<(&'static str, String)>, k: &'static str, v: String| {
        if let Some(slot) = params.iter_mut().find(|(key, _)| *key == k) {
            slot.1 = v;
        } else {
            params.push((k, v));
        }
    };
    let term = c
        .search_term
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map(|t| t.replace('+', "%20"));
    let mut search_type = c.search_type.clone();
    let mode_available = match c.kind {
        Kind::Movie => {
            if let (Some(id), true) = (c.tmdb_id, caps.movie_has("tmdbId")) {
                put(&mut params, "tmdbid", id.to_string());
            }
            if let (true, true) = (set(&c.imdb_id), caps.movie_has("imdbId")) {
                put(&mut params, "imdbid", c.imdb_id.clone().unwrap_or_default());
            }
            if let (Some(id), true) = (c.trakt_id, caps.movie_has("traktId")) {
                put(&mut params, "traktid", id.to_string());
            }
            caps.movie_available()
        }
        Kind::Music => {
            if set(&c.artist) && caps.music_has("artist") {
                put(&mut params, "artist", c.artist.clone().unwrap_or_default());
            }
            if set(&c.album) && caps.music_has("album") {
                put(&mut params, "album", c.album.clone().unwrap_or_default());
            }
            caps.music_available()
        }
        Kind::Tv => {
            if let (Some(id), true) = (c.tvdb_id, caps.tv_has("tvdbId")) {
                put(&mut params, "tvdbid", id.to_string());
            }
            if let (Some(id), true) = (c.tmdb_id, caps.tv_has("tmdbId")) {
                put(&mut params, "tmdbid", id.to_string());
            }
            if set(&c.imdb_id) && caps.tv_has("imdbId") {
                put(&mut params, "imdbid", c.imdb_id.clone().unwrap_or_default());
            }
            if let (Some(id), true) = (c.tvmaze_id, caps.tv_has("tvMazeId")) {
                put(&mut params, "tvmazeid", id.to_string());
            }
            if let (Some(id), true) = (c.rid, caps.tv_has("rId")) {
                put(&mut params, "rid", id.to_string());
            }
            if let (Some(season), true) = (c.season, caps.tv_has("season")) {
                // NNTMux reads `season=0` as none.
                put(
                    &mut params,
                    "season",
                    if season == 0 {
                        "00".into()
                    } else {
                        season.to_string()
                    },
                );
            }
            if set(&c.episode) && caps.tv_has("ep") {
                put(&mut params, "ep", c.episode.clone().unwrap_or_default());
            }
            caps.tv_available()
        }
        Kind::Book => {
            if set(&c.author) && caps.book_has("author") {
                put(&mut params, "author", c.author.clone().unwrap_or_default());
            }
            if set(&c.title) && caps.book_has("title") {
                put(&mut params, "title", c.title.clone().unwrap_or_default());
            }
            caps.book_available()
        }
        Kind::Basic => caps.search_available(),
    };
    if c.kind == Kind::Basic {
        if let (Some(t), true) = (&term, caps.search_available()) {
            put(&mut params, "q", t.clone());
        }
    } else if params.is_empty() {
        // Sphinx returns garbage for an id-less query: plain `t=search`.
        search_type = "search".into();
        if let (Some(t), true) = (&term, caps.search_available()) {
            put(&mut params, "q", t.clone());
        }
    } else if let (Some(t), true) = (&term, mode_available) {
        put(&mut params, "q", t.clone());
    }
    let mut url = format!("{}?t={}&extended=1", settings.api_url(), search_type);
    let mut cats: Vec<String> = Vec::new();
    for cat in caps.categories.map_to_trackers(&c.categories) {
        if !cats.contains(&cat) {
            cats.push(cat);
        }
    }
    if !cats.is_empty() {
        url.push_str("&cat=");
        url.push_str(&cats.join(","));
    }
    if let Some(extra) = &settings.additional_parameters {
        url.push_str(extra);
    }
    if let Some(key) = &settings.api_key {
        url.push_str("&apikey=");
        url.push_str(key);
    }
    if let Some(limit) = c.limit.filter(|l| *l > 0) {
        put(&mut params, "limit", limit.to_string());
    }
    if let Some(offset) = c.offset {
        put(&mut params, "offset", offset.to_string());
    }
    if let Some(v) = c.min_age {
        put(&mut params, "minage", v.to_string());
    }
    if let Some(v) = c.max_age {
        put(&mut params, "maxage", v.to_string());
    }
    if let Some(v) = c.min_size {
        put(&mut params, "minsize", v.to_string());
    }
    if let Some(v) = c.max_size {
        put(&mut params, "maxsize", v.to_string());
    }
    if !params.is_empty() {
        url.push('&');
        url.push_str(
            &params
                .iter()
                .map(|(k, v)| format!("{k}={}", url_encode(v)))
                .collect::<Vec<_>>()
                .join("&"),
        );
    }
    (url, search_type)
}

/// `UserAgentParser.ParseSource`: the client a request comes from, as
/// Prowlarr's history and statistics name it. The pattern,
/// `^(?<agent>[a-z0-9]+)(?:\/.+(?:\(.*\))?|$)` with case ignored, is the
/// leading ASCII word followed by the end, or by `/` and more.
pub fn parse_source(user_agent: Option<&str>) -> String {
    let agent = user_agent.unwrap_or("").trim();
    if agent.starts_with("Mozilla/5.0") {
        return "Other".into();
    }
    let word = agent
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(agent.len());
    let rest = &agent[word..];
    if word > 0 && (rest.is_empty() || (rest.starts_with('/') && rest.len() > 1)) {
        agent[..word].to_string()
    } else {
        "Other".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_tokens_become_parameters() {
        let mut r = NewznabRequest {
            t: Some("tvsearch".into()),
            q: Some("{tvdbid:448176}{season:1}{episode:1}".into()),
            ..Default::default()
        };
        r.query_to_params();
        assert_eq!(r.tvdbid, Some(448176));
        assert_eq!(r.season, Some(1));
        assert_eq!(r.ep.as_deref(), Some("1"));
        assert_eq!(r.q.as_deref(), Some(""));
        let mut m = NewznabRequest {
            t: Some("movie".into()),
            q: Some("Nightmare Alley {imdbid:tt14849194}".into()),
            ..Default::default()
        };
        m.query_to_params();
        assert_eq!(m.imdbid.as_deref(), Some("tt14849194"));
        assert_eq!(m.q.as_deref(), Some("Nightmare Alley"));
    }

    #[test]
    fn sources_as_prowlarr_reads_them() {
        assert_eq!(parse_source(Some("Sonarr/4.0.0.1 (ubuntu 24.04)")), "Sonarr");
        assert_eq!(parse_source(Some("Python-urllib/3.13")), "Other");
        assert_eq!(parse_source(Some("Mozilla/5.0 (X11)")), "Other");
        assert_eq!(parse_source(None), "Other");
        assert_eq!(parse_source(Some("curl")), "curl");
    }

    #[test]
    fn an_id_less_tv_search_asks_plain_search() {
        let settings = NabSettings {
            base_url: "https://api.nzbgeek.info".into(),
            api_path: "/api".into(),
            api_key: Some("key".into()),
            additional_parameters: None,
        };
        let caps = Capabilities {
            tv: vec!["q".into(), "tvdbId".into(), "season".into(), "ep".into()],
            ..Capabilities::default()
        };
        let c = Criteria {
            kind: Kind::Tv,
            search_type: "tvsearch".into(),
            limit: Some(100),
            offset: Some(0),
            ..Default::default()
        };
        let (url, t) = request_url(&settings, &caps, &c);
        assert_eq!(t, "search");
        assert_eq!(
            url,
            "https://api.nzbgeek.info/api?t=search&extended=1&apikey=key&limit=100&offset=0"
        );
        let c = Criteria {
            tvdb_id: Some(448176),
            season: Some(1),
            episode: Some("1".into()),
            search_term: Some("The Pitt".into()),
            ..c
        };
        let (url, t) = request_url(&settings, &caps, &c);
        assert_eq!(t, "tvsearch");
        assert_eq!(
            url,
            "https://api.nzbgeek.info/api?t=tvsearch&extended=1&apikey=key&tvdbid=448176&season=1&ep=1&q=The+Pitt&limit=100&offset=0"
        );
    }
}
