//! RuTracker.org (`Definitions/RuTracker.cs`): a semi-private Russian
//! tracker scraped from its `tracker.php` pages (windows-1251), with a
//! login form, its forums as categories, release titles rewritten for
//! Sonarr and Radarr (`RuTrackerTitleParser`), and magnet links read from
//! the topic page when the settings ask for them.

use serde_json::Value;

use super::html::Page;
use super::util::{self, Nvc, ACCEPT_HTML};
use super::{map_all, params, Chain, Login, LoginState, ParseError, Side, Site, Spec};
use crate::prowlarr::caps::Capabilities;
use crate::prowlarr::cardigann::http::{Method, Request, Response};
use crate::prowlarr::cardigann::parseutil;
use crate::prowlarr::categories::IndexerCategory;
use crate::prowlarr::release::{Protocol, Release, Torrent};
use crate::prowlarr::search::{Criteria, Kind};

static SPEC: Spec = Spec {
    privacy: "semiPrivate",
    encoding: encoding_rs::WINDOWS_1251,
    legacy_urls: &["https://rutracker.nl/"],
    ..Spec::torrent("RuTracker", &["https://rutracker.org/", "https://rutracker.net/"])
};

pub struct RuTracker {
    base_url: String,
    username: String,
    password: String,
    russian_letters: bool,
    use_magnet_links: bool,
    add_russian_to_title: bool,
    move_first_tags: bool,
    move_all_tags: bool,
}

pub fn site(implementation: &str, settings: &Value) -> Option<Box<dyn Site>> {
    if implementation != "RuTracker" {
        return None;
    }
    let s = |k: &str| settings[k].as_str().unwrap_or("").to_string();
    let b = |k: &str| settings[k].as_bool().unwrap_or(false);
    Some(Box::new(RuTracker {
        base_url: super::base_url_of(&SPEC, settings),
        username: s("username"),
        password: s("password"),
        russian_letters: b("russianLetters"),
        use_magnet_links: b("useMagnetLinks"),
        add_russian_to_title: b("addRussianToTitle"),
        move_first_tags: b("moveFirstTagsToEndOfReleaseTitle"),
        move_all_tags: b("moveAllTagsToEndOfReleaseTitle"),
    }))
}

impl RuTracker {
    fn login_url(&self) -> String {
        format!("{}forum/login.php", self.base_url)
    }

    /// `GetPagedRequests`.
    fn request(&self, term: Option<&str>, categories: Option<&[String]>, season: i32) -> Request {
        static NOT_LETTERS: util::Re = util::Re::new(|| util::regex("[^a-zA-Zа-яА-ЯёЁ0-9]+"));
        let mut p = Nvc::new();
        let term = term.unwrap_or("");
        if term.trim().is_empty() {
            p.set("nm", term);
        } else {
            let mut search = util::replace_all(&NOT_LETTERS, term, "%").replace('-', " ");
            if season != 0 {
                search.push_str(&format!(" ТВ | Сезон: {season}"));
            }
            p.set("nm", search);
        }
        if let Some(cats) = categories.filter(|c| !c.is_empty()) {
            p.set("f", cats.join(","));
        }
        let mut url = format!("{}forum/tracker.php", self.base_url);
        if !p.0.is_empty() {
            url.push('?');
            url.push_str(&p.query_string());
        }
        let mut r = util::indexer_request(&url, Some(ACCEPT_HTML));
        r.allow_auto_redirect = false;
        r.encoding = SPEC.encoding;
        r
    }

    /// `ParseReleaseRow`.
    fn row(
        &self,
        page: &Page,
        row: super::html::NodeId,
        caps: &Capabilities,
    ) -> Result<Option<Release>, ParseError> {
        let Some(download) = page.q(row, "td.tor-size > a.tr-dl") else {
            return Ok(None);
        };
        let details = page
            .q(row, "td.t-title-col > div.t-title > a.tLink")
            .ok_or_else(|| {
                ParseError::Other("Object reference not set to an instance of an object.".into())
            })?;
        let info = format!(
            "{}forum/{}",
            self.base_url,
            page.attr(details, "href").unwrap_or_default()
        );
        let download = format!(
            "{}forum/{}",
            self.base_url,
            page.attr(download, "href").unwrap_or_default()
        );
        let title = page.text(details).trim().to_string();
        let forum = page.q_attr(row, "td.f-name-col > div.f-name > a", "href");
        let cat = forum
            .as_deref()
            .map(|f| parseutil::get_argument_from_query_string(f, "f"))
            .transpose()
            .map_err(ParseError::Other)?
            .unwrap_or_default();
        let categories = caps.categories.map_tracker_to_newznab(&cat);
        let size = parseutil::get_bytes(
            &page
                .q_attr(row, "td.tor-size", "data-ts_text")
                .unwrap_or_default(),
        )
        .map_err(ParseError::Other)?;
        let mut seeders = 0;
        if let Some(cell) = page.q(row, "td:nth-child(7)") {
            if !page.text(cell).contains("дн") {
                let text = page.q_text(cell, "b").unwrap_or_default();
                if !text.trim().is_empty() {
                    seeders = parseutil::coerce_int(&text).map_err(ParseError::Other)?;
                }
            }
        }
        let leechers = parseutil::coerce_int(&page.q_text(row, "td:nth-child(8)").unwrap_or_default())
            .map_err(ParseError::Other)?;
        let grabs = parseutil::coerce_int(&page.q_text(row, "td:nth-child(9)").unwrap_or_default())
            .map_err(ParseError::Other)?;
        let added = page
            .q_attr(row, "td:nth-child(10)", "data-ts_text")
            .unwrap_or_default();
        let published = util::from_unix(util::parse_long(Some(&added))?);
        let mut r = Release::new(Protocol::Torrent);
        r.guid = Some(info.clone());
        r.info_url = Some(info.clone());
        r.download_url = Some(if self.use_magnet_links { info } else { download });
        r.title = Some(parse_title(
            &title,
            &categories,
            self.russian_letters,
            self.move_first_tags,
            self.move_all_tags,
            self.add_russian_to_title,
        ));
        r.description = Some(title);
        r.categories = categories;
        r.size = Some(size);
        r.grabs = Some(grabs);
        r.publish_date = published;
        r.torrent = Some(Torrent {
            seeders: Some(seeders),
            peers: Some(leechers + seeders),
            download_volume_factor: Some(1.0),
            upload_volume_factor: Some(1.0),
            minimum_ratio: Some(1.0),
            minimum_seed_time: Some(0),
            ..Torrent::default()
        });
        Ok(Some(r))
    }
}

impl Site for RuTracker {
    fn spec(&self) -> &Spec {
        &SPEC
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn capabilities(&self) -> Capabilities {
        let mut caps = Capabilities {
            tv: params(&["q", "season", "ep"]),
            movie: params(&["q"]),
            music: params(&["q"]),
            book: params(&["q"]),
            supports_raw_search: true,
            ..Capabilities::default()
        };
        map_all(&mut caps, CATEGORIES);
        caps
    }

    fn requests(&self, c: &Criteria, caps: &Capabilities) -> Chain {
        let season = if c.kind == Kind::Tv {
            c.season.unwrap_or(0)
        } else {
            0
        };
        let term = c.search_term.as_deref();
        let mut chain = Chain::default();
        if !c.categories.is_empty() {
            let mut cats: Vec<String> = Vec::new();
            for t in caps.categories.map_to_trackers(&c.categories) {
                if !cats.contains(&t) {
                    cats.push(t);
                }
            }
            for chunk in cats.chunks(200) {
                chain.add(vec![self.request(term, Some(chunk), season)]);
            }
        } else {
            chain.add(vec![self.request(term, None, season)]);
        }
        chain
    }

    fn parse(&self, r: &Response, caps: &Capabilities, _side: &mut Side) -> Result<Vec<Release>, ParseError> {
        let page = Page::parse(&r.content());
        let mut out = Vec::new();
        for row in page.qa(page.root(), "table#tor-tbl > tbody > tr") {
            if let Some(release) = self.row(&page, row, caps)? {
                out.push(release);
            }
        }
        Ok(super::gazelle::by_date_desc(out))
    }

    fn login_needed(&self, r: &Response) -> bool {
        r.redirect_url().contains("login.php") || !r.content().contains("id=\"logged-in-username\"")
    }

    fn login(&self, state: &LoginState<'_>) -> Result<Login, ParseError> {
        match state.answers {
            [] => {
                let mut r = Request::new(Method::Post, self.login_url());
                r.allow_auto_redirect = true;
                r.encoding = SPEC.encoding;
                r.set_form(&[
                    ("login_username".into(), self.username.clone()),
                    ("login_password".into(), self.password.clone()),
                    ("login".into(), "Login".into()),
                    ("redirect".into(), "index.php".into()),
                ]);
                r.set_header("Referer", Some(&self.login_url()));
                Ok(Login::Send {
                    request: r,
                    auth: true,
                })
            }
            [.., last] => {
                let content = last.content();
                if !content.contains("id=\"logged-in-username\"") {
                    let page = Page::parse(&content);
                    let message = page
                        .q_text(page.root(), "h4.warnColor1.tCenter.mrg_16, div.msg-main")
                        .map(|m| m.trim().to_string());
                    return Err(ParseError::Auth(
                        message.unwrap_or_else(|| "RuTracker Auth Failed".into()),
                    ));
                }
                Ok(Login::Done(Some(last.cookies.clone())))
            }
        }
    }

    fn download_lookup(&self, link: &str, cookies: Option<&[(String, String)]>) -> Option<Request> {
        let path_and_query = reqwest::Url::parse(link)
            .map(|u| {
                format!(
                    "{}{}",
                    u.path(),
                    u.query().map(|q| format!("?{q}")).unwrap_or_default()
                )
            })
            .unwrap_or_default();
        if !self.use_magnet_links || !path_and_query.contains("viewtopic.php?t=") {
            return None;
        }
        let mut r = Request::new(Method::Get, link);
        r.set_cookies(cookies.unwrap_or(&[]));
        r.set_header("Accept", Some(ACCEPT_HTML));
        r.encoding = SPEC.encoding;
        r.suppress_http_error = true;
        Some(r)
    }

    fn download_link(&self, link: &str, answer: &Response) -> Result<String, ParseError> {
        let page = Page::parse(&answer.content());
        page.q_attr(
            page.root(),
            "table.attach a.magnet-link[href^=\"magnet:?\"]",
            "href",
        )
        .ok_or_else(|| ParseError::Other(format!("Failed to fetch magnet link from {link}")))
    }
}

// --- RuTrackerTitleParser

fn is_tv(categories: &[IndexerCategory]) -> bool {
    categories.iter().any(|c| (5000..6000).contains(&c.id))
}

fn is_movie(categories: &[IndexerCategory]) -> bool {
    categories.iter().any(|c| (2000..3000).contains(&c.id))
}

/// `\p{IsCyrillic}` inside a character class.
const CYRILLIC: &str = r"\x{0400}-\x{04FF}";

/// The characters `string.Trim` takes off a title.
pub(super) const TRIMMED: &[char] = &[' ', '&', ',', '.', '!', '?', '+', '-', '_', '|', '/', '\\', ':'];

/// `Regex.Replace` with a pattern written once.
pub(super) fn replace(pattern: &str, text: &str, with: &str) -> String {
    util::replace_all(&util::regex(pattern), text, with)
}

/// The matches of `FindTagsInTitlesRegexList`'s balancing patterns: each
/// `open` whose bracket closes, the brackets nested inside it balanced, in
/// order and not overlapping, as (char index, text).
pub(super) fn balanced(text: &str, open: char, close: char) -> Vec<(usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == open {
            let mut depth = 0usize;
            let mut end = None;
            for (j, &c) in chars.iter().enumerate().skip(i + 1) {
                if c == open {
                    depth += 1;
                } else if c == close {
                    if depth == 0 {
                        end = Some(j);
                        break;
                    }
                    depth -= 1;
                }
            }
            if let Some(end) = end {
                out.push((i, chars[i..=end].iter().collect()));
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// `MoveFirstTagsToEndOfReleaseTitle`: the tags the title starts with, in
/// round then square brackets, moved to its end.
pub(super) fn move_first_tags(input: &str) -> String {
    let mut output = input.to_string();
    for (open, close) in [('(', ')'), ('[', ']')] {
        let mut expected = 0usize;
        for (index, tag) in balanced(&output.clone(), open, close) {
            if index > expected {
                let chars: Vec<char> = output.chars().collect();
                let substring: String = chars
                    .get(expected..index)
                    .map(|s| s.iter().collect())
                    .unwrap_or_default();
                if substring.trim().is_empty() {
                    expected = index;
                } else {
                    break;
                }
            }
            output = format!("{} {tag}", output.replacen(&tag, "", 1))
                .trim()
                .to_string();
            expected += tag.chars().count();
        }
    }
    output.trim().to_string()
}

/// `MoveAllTagsToEndOfReleaseTitle`.
fn move_all_tags(input: &str) -> String {
    let mut output = input.to_string();
    for (open, close) in [('(', ')'), ('[', ']')] {
        for (_, tag) in balanced(input, open, close) {
            output = format!("{} {tag}", output.replace(&tag, "")).trim().to_string();
        }
    }
    output.trim().to_string()
}

/// The Cyrillic letters and what goes with them (`_stripCyrillicRegex`).
pub(super) fn strip_cyrillic(title: &str) -> String {
    let pattern = format!(
        r"(?i)(\([{c}\W]+\))|(^[{c}\W\d]+/ )|([{c} \-]+,+)|([{c}]+)",
        c = CYRILLIC
    );
    replace(&pattern, title, "")
        .trim_matches(|c| c == ' ' || c == '-')
        .to_string()
}

/// `RuTrackerTitleParser.Parse`.
pub fn parse_title(
    title: &str,
    categories: &[IndexerCategory],
    strip_cyrillic_letters: bool,
    move_first: bool,
    move_all: bool,
    add_russian: bool,
) -> String {
    let mut t = replace(r"(?i)\p{Pd}", title, "-");
    t = replace(r"(?i)\b(2160p), 4K\b", &t, "${1}");
    let tv = is_tv(categories);
    let movie = is_movie(categories);
    if tv {
        t = replace(r"\s(\d+),(\d+)", &t, " ${1}-${2}");
        t = replace(r"(?i)([\s-])Х+([\s\)\]])", &t, "${1}XX${2}");
        t = replace(
            r"(?i)Сезон\s*[:]*\s+(\d+).+(?:Серии|Эпизод|Выпуски)+\s*[:]*\s+(\d+(?:-\d+)?)\s*из\s*([\w?])",
            &t,
            "S${1}E${2} of ${3}",
        );
        t = replace(
            r"(?i)Сезон\s*[:]*\s+(\d+).+(?:Серии|Эпизод|Выпуски)+\s*[:]*\s+(\d+(?:-\d+)?)",
            &t,
            "S${1}E${2}",
        );
        t = replace(r"(?i)Сезон\s*[:]*\s+(\d+(?:-\d+)?)", &t, "S${1}");
        t = replace(
            r"(?i)(?:Серии|Эпизод|Выпуски)+\s*[:]*\s+(\d+(?:-\d+)?)\s*из\s*([\w?])",
            &t,
            "E${1} of ${2}",
        );
        t = replace(
            r"(?i)(?:Серии|Эпизод|Выпуски)+\s*[:]*\s+(\d+(?:-\d+)?)",
            &t,
            "E${1}",
        );
        t = replace(r"(?i)ТВ[-]*(?:(\d+))", &t, "S${1}");
        t = replace(r"(?i)\[(\d+(\+\d+)?)\s+из\s+(\d+(\+\d+)?)\]", &t, "E${1} of ${3}");
    } else if movie {
        t = replace(r"(?i)\bBlu-ray Disc\b", &t, "BR-DISK");
    }
    if tv || movie {
        t = replace(&format!(r"(?i)(\([{CYRILLIC}\W]+)(?:\s/\s(.+?))?\)"), &t, "");
        t = replace(r"((?:\dx\s)?(?:[A-Z])?VO\s\(.+?\))", &t, "");
        t = replace(r"(.*)(.R5.)(.*)", &t, "${1}");
        t = replace(r"(\bSub\b[^+]*\b|\b[\+]*Sub[\+]*\b)", &t, "");
    }
    // The original writes "\bRUS\b" in a plain C# string: backspaces, which
    // no title holds, so the tag is always added.
    if add_russian && (tv || movie) && !util::is_match(&util::regex("(?i)\u{8}RUS\u{8}"), &t) {
        t.push_str(" RUS");
    }
    if strip_cyrillic_letters {
        t = strip_cyrillic(&t);
    }
    if move_all {
        t = move_all_tags(&t);
    } else if move_first {
        t = move_first_tags(&t);
    }
    t = replace(r"(?i)\b-Rip\b", &t, "Rip");
    t = replace(r"(?i)\bHDTVRip\b", &t, "HDTV");
    t = replace(r"(?i)\bWEB-DLRip\b", &t, "WEB-DL");
    t = replace(r"(?i)\bWEBDLRip\b", &t, "WEB-DL");
    t = replace(r"(?i)\bWEBDL\b", &t, "WEB-DL");
    t = replace(r"(?i)\bКураж-Бамбей\b", &t, "kurazh");
    t = replace(r"\(\s*/\s*", &t, "(");
    t = replace(r"\s*/\s*\)", &t, ")");
    t = replace(r"[\[\(]\s*[\)\]]", &t, "");
    t = replace(r"\s+\+(?:\s+\+)+\s+", &t, " + ");
    t = t.trim_matches(TRIMMED).to_string();
    t = replace(r"\s+", &t, " ");
    t.trim().to_string()
}

/// `SetCapabilities`' forums: id, standard category, the forum's name.
const CATEGORIES: &[(&str, &str, &str)] = &[
    ("22", "Movies", "Наше кино"),
    ("941", "Movies", "|- Кино СССР"),
    ("1666", "Movies", "|- Детские отечественные фильмы"),
    ("376", "Movies", "|- Авторские дебюты"),
    (
        "106",
        "Movies",
        "|- Фильмы России и СССР на национальных языках [без перевода]",
    ),
    ("7", "MoviesForeign", "Зарубежное кино"),
    ("187", "MoviesForeign", "|- Классика мирового кинематографа"),
    ("2090", "MoviesForeign", "|- Фильмы до 1990 года"),
    ("2221", "MoviesForeign", "|- Фильмы 1991-2000"),
    ("2091", "MoviesForeign", "|- Фильмы 2001-2005"),
    ("2092", "MoviesForeign", "|- Фильмы 2006-2010"),
    ("2093", "MoviesForeign", "|- Фильмы 2011-2015"),
    ("2200", "MoviesForeign", "|- Фильмы 2016-2020"),
    ("1950", "MoviesForeign", "|- Фильмы 2021-2025"),
    ("252", "MoviesForeign", "|- Фильмы 2026"),
    ("2540", "MoviesForeign", "|- Фильмы ближнего зарубежья"),
    ("934", "MoviesForeign", "|- Азиатские фильмы"),
    ("505", "MoviesForeign", "|- Индийское кино"),
    ("212", "MoviesForeign", "|- Сборники фильмов"),
    ("2459", "MoviesForeign", "|- Короткий метр"),
    ("1235", "MoviesForeign", "|- Грайндхаус"),
    ("166", "MoviesForeign", "|- Зарубежные фильмы без перевода"),
    ("185", "Audio", "|- Звуковые дорожки и Переводы"),
    ("124", "MoviesOther", "Арт-хаус и авторское кино"),
    (
        "1543",
        "MoviesOther",
        "|- Короткий метр (Арт-хаус и авторское кино)",
    ),
    (
        "709",
        "MoviesOther",
        "|- Документальные фильмы (Арт-хаус и авторское кино)",
    ),
    ("1577", "MoviesOther", "|- Анимация (Арт-хаус и авторское кино)"),
    ("511", "TVOther", "Театр"),
    ("1493", "TVOther", "|- Спектакли без перевода"),
    ("93", "MoviesDVD", "DVD Video"),
    (
        "905",
        "MoviesDVD",
        "|- Классика мирового кинематографа (DVD Video)",
    ),
    ("101", "MoviesDVD", "|- Зарубежное кино (DVD Video)"),
    ("100", "MoviesDVD", "|- Наше кино (DVD Video)"),
    ("877", "MoviesDVD", "|- Фильмы Ближнего Зарубежья (DVD Video)"),
    ("1576", "MoviesDVD", "|- Азиатские фильмы (DVD Video)"),
    ("572", "MoviesDVD", "|- Арт-хаус и авторское кино (DVD Video)"),
    ("2220", "MoviesDVD", "|- Индийское кино (DVD Video)"),
    ("1670", "MoviesDVD", "|- Грайндхаус (DVD Video)"),
    ("2198", "MoviesHD", "HD Video"),
    (
        "2199",
        "MoviesHD",
        "|- Классика мирового кинематографа (HD Video)",
    ),
    ("313", "MoviesHD", "|- Зарубежное кино (HD Video)"),
    ("312", "MoviesHD", "|- Наше кино (HD Video)"),
    ("1247", "MoviesHD", "|- Фильмы Ближнего Зарубежья (HD Video)"),
    ("2201", "MoviesHD", "|- Азиатские фильмы (HD Video)"),
    ("2339", "MoviesHD", "|- Арт-хаус и авторское кино (HD Video)"),
    ("140", "MoviesHD", "|- Индийское кино (HD Video)"),
    ("194", "MoviesHD", "|- Грайндхаус (HD Video)"),
    ("718", "MoviesUHD", "UHD Video"),
    (
        "775",
        "MoviesUHD",
        "|- Классика мирового кинематографа (UHD Video)",
    ),
    ("1457", "MoviesUHD", "|- Зарубежное кино (UHD Video)"),
    ("1940", "MoviesUHD", "|- Наше кино (UHD Video)"),
    ("272", "MoviesUHD", "|- Азиатские фильмы (UHD Video)"),
    ("271", "MoviesUHD", "|- Арт-хаус и авторское кино (UHD Video)"),
    ("352", "Movies3D", "3D/Стерео Кино, Видео, TV и Спорт"),
    ("549", "Movies3D", "|- 3D Кинофильмы"),
    ("1213", "Movies3D", "|- 3D Мультфильмы"),
    ("2109", "Movies3D", "|- 3D Документальные фильмы"),
    ("514", "Movies3D", "|- 3D Спорт"),
    (
        "2097",
        "Movies3D",
        "|- 3D Ролики, Музыкальное видео, Трейлеры к фильмам",
    ),
    ("4", "Movies", "Мультфильмы"),
    ("84", "MoviesUHD", "|- Мультфильмы (UHD Video)"),
    ("2343", "MoviesHD", "|- Отечественные мультфильмы (HD Video)"),
    ("930", "MoviesHD", "|- Иностранные мультфильмы (HD Video)"),
    (
        "2365",
        "MoviesHD",
        "|- Иностранные короткометражные мультфильмы (HD Video)",
    ),
    ("1900", "MoviesDVD", "|- Отечественные мультфильмы (DVD)"),
    (
        "2258",
        "MoviesDVD",
        "|- Иностранные короткометражные мультфильмы (DVD)",
    ),
    ("521", "MoviesDVD", "|- Иностранные мультфильмы (DVD)"),
    ("208", "Movies", "|- Отечественные мультфильмы"),
    ("539", "Movies", "|- Отечественные полнометражные мультфильмы"),
    ("2183", "MoviesForeign", "|- Мультфильмы Ближнего Зарубежья"),
    ("209", "MoviesForeign", "|- Иностранные мультфильмы"),
    (
        "484",
        "MoviesForeign",
        "|- Иностранные короткометражные мультфильмы",
    ),
    ("822", "Movies", "|- Сборники мультфильмов"),
    ("181", "Movies", "|- Мультфильмы без перевода"),
    ("921", "TV", "Мультсериалы"),
    ("815", "TVSD", "|- Мультсериалы (SD Video)"),
    ("816", "TVHD", "|- Мультсериалы (DVD Video)"),
    ("1460", "TVHD", "|- Мультсериалы (HD Video)"),
    ("498", "TVUHD", "|- Мультсериалы (UHD Video)"),
    ("33", "TVAnime", "Аниме"),
    ("1106", "TVAnime", "|- Онгоинги (HD Video)"),
    ("1105", "TVAnime", "|- Аниме (HD Video)"),
    ("599", "TVAnime", "|- Аниме (DVD Video)"),
    ("1389", "TVAnime", "|- Аниме (SD Video)"),
    ("1391", "TVAnime", "|- Аниме (плеерный подраздел)"),
    ("2491", "TVAnime", "|- Аниме (QC подраздел)"),
    ("2544", "TVAnime", "|- Ван-Пис"),
    ("1642", "TVAnime", "|- Гандам"),
    ("1390", "TVAnime", "|- Наруто"),
    ("404", "TVAnime", "|- Покемоны"),
    ("1277", "TVAnime", "|- Дунхуа и Эни"),
    ("809", "Audio", "|- Звуковые дорожки (Аниме)"),
    ("2484", "TVAnime", "|- Артбуки и журналы (Аниме)"),
    ("1386", "TVAnime", "|- Обои, сканы, аватары, арт"),
    ("1387", "TVAnime", "|- AMV и другие ролики"),
    ("9", "TV", "Русские сериалы"),
    ("812", "TVUHD", "|- Русские сериалы (UHD Video)"),
    ("81", "TVHD", "|- Русские сериалы (HD Video)"),
    ("920", "TVSD", "|- Русские сериалы (DVD Video)"),
    ("80", "TV", "|- Сельский детектив"),
    ("1535", "TV", "|- По законам военного времени"),
    ("188", "TV", "|- Московские тайны"),
    ("91", "TV", "|- Я знаю твои секреты"),
    ("990", "TV", "|- Универ / Универ. Новая общага / СашаТаня"),
    ("1408", "TV", "|- Женская версия"),
    ("175", "TV", "|- След"),
    ("79", "TV", "|- Некрасивая подружка"),
    ("104", "TV", "|- Психология преступления"),
    ("189", "TVForeign", "Зарубежные сериалы"),
    ("842", "TVForeign", "|- Новинки и сериалы в стадии показа"),
    ("235", "TVForeign", "|- Сериалы США и Канады"),
    ("242", "TVForeign", "|- Сериалы Великобритании и Ирландии"),
    ("819", "TVForeign", "|- Скандинавские сериалы"),
    ("1531", "TVForeign", "|- Испанские сериалы"),
    ("721", "TVForeign", "|- Итальянские сериалы"),
    ("1102", "TVForeign", "|- Европейские сериалы"),
    (
        "1120",
        "TVForeign",
        "|- Сериалы стран Африки, Ближнего и Среднего Востока",
    ),
    ("1214", "TVForeign", "|- Сериалы Австралии и Новой Зеландии"),
    ("489", "TVForeign", "|- Сериалы Ближнего Зарубежья"),
    (
        "387",
        "TVForeign",
        "|- Сериалы совместного производства нескольких стран",
    ),
    (
        "1359",
        "TVForeign",
        "|- Веб-сериалы, Вебизоды к сериалам и Пилотные серии сериалов",
    ),
    ("184", "TVForeign", "|- Бесстыжие / Shameless (US)"),
    ("1417", "TVForeign", "|- Во все тяжкие / Breaking Bad"),
    ("1449", "TVForeign", "|- Игра престолов / Game of Thrones"),
    ("504", "TVForeign", "|- Клан Сопрано / The Sopranos"),
    ("372", "TVForeign", "|- Сверхъестественное / Supernatural"),
    ("110", "TVForeign", "|- Секретные материалы / The X-Files"),
    ("121", "TVForeign", "|- Твин пикс / Twin Peaks"),
    ("507", "TVForeign", "|- Теория большого взрыва + Детство Шелдона"),
    ("536", "TVForeign", "|- Форс-мажоры / Костюмы в законе / Suits"),
    (
        "1144",
        "TVForeign",
        "|- Ходячие мертвецы + Бойтесь ходячих мертвецов",
    ),
    ("195", "TVForeign", "|- Для некондиционных раздач"),
    ("2366", "TVHD", "Зарубежные сериалы (HD Video)"),
    ("1803", "TVHD", "|- Новинки и сериалы в стадии показа (HD Video)"),
    ("266", "TVHD", "|- Сериалы США и Канады (HD Video)"),
    ("193", "TVHD", "|- Сериалы Великобритании и Ирландии (HD Video)"),
    ("1690", "TVHD", "|- Скандинавские сериалы (HD Video)"),
    ("1459", "TVHD", "|- Европейские сериалы (HD Video)"),
    (
        "1463",
        "TVHD",
        "|- Сериалы стран Африки, Ближнего и Среднего Востока (HD Video)",
    ),
    ("825", "TVHD", "|- Сериалы Австралии и Новой Зеландии (HD Video)"),
    ("1248", "TVHD", "|- Сериалы Ближнего Зарубежья (HD Video)"),
    (
        "1288",
        "TVHD",
        "|- Сериалы совместного производства нескольких стран (HD Video)",
    ),
    ("265", "TVHD", "|- Игра престолов / Game of Thrones (HD Video)"),
    ("2404", "TVHD", "|- Сверхъестественное / Supernatural (HD Video)"),
    ("2405", "TVHD", "|- Секретные материалы / The X-Files (HD Video)"),
    ("2370", "TVHD", "|- Твин пикс / Twin Peaks (HD Video)"),
    (
        "2396",
        "TVHD",
        "|- Теория Большого Взрыва / The Big Bang Theory (HD Video)",
    ),
    (
        "2398",
        "TVHD",
        "|- Ходячие мертвецы + Бойтесь ходячих мертвецов (HD Video)",
    ),
    ("1498", "TVHD", "|- Для некондиционных раздач (HD Video)"),
    ("119", "TVUHD", "Зарубежные сериалы (UHD Video)"),
    (
        "1171",
        "TVUHD",
        "З|- Новинки и сериалы в стадии показа (UHD Video)",
    ),
    ("1669", "TVUHD", "|- Сериалы США и Канады (UHD Video)"),
    (
        "2393",
        "TVUHD",
        "|- Сериалы Великобритании и Ирландии (UHD Video)",
    ),
    ("625", "TVUHD", "|- Европейские сериалы (UHD Video)"),
    (
        "1949",
        "TVUHD",
        "|- Сериалы Австралии и Новой Зеландии (UHD Video)",
    ),
    (
        "173",
        "TVUHD",
        "|- Сериалы совместного производства нескольких стран (UHD Video)",
    ),
    ("273", "TVUHD", "|- Для некондиционных раздач (UHD Video)"),
    ("911", "TVForeign", "Сериалы Латинской Америки, Турции и Индии"),
    ("325", "TVForeign", "|- Сериалы Аргентины"),
    ("534", "TVForeign", "|- Сериалы Бразилии"),
    ("594", "TVForeign", "|- Сериалы Венесуэлы"),
    ("1301", "TVForeign", "|- Сериалы Индии"),
    ("607", "TVForeign", "|- Сериалы Колумбии"),
    (
        "1574",
        "TVForeign",
        "|- Сериалы Латинской Америки с озвучкой (раздачи папками)",
    ),
    ("1539", "TVForeign", "|- Сериалы Латинской Америки с субтитрами"),
    ("694", "TVForeign", "|- Сериалы Мексики"),
    ("781", "TVForeign", "|- Сериалы совместного производства"),
    ("704", "TVForeign", "|- Сериалы Турции"),
    ("1537", "TVForeign", "|- Для некондиционных раздач"),
    ("2100", "TVForeign", "Азиатские сериалы"),
    ("820", "TVForeign", "|- Азиатские сериалы (UHD Video)"),
    ("915", "TVForeign", "|- Корейские сериалы"),
    ("1242", "TVForeign", "|- Корейские сериалы (HD Video)"),
    ("717", "TVForeign", "|- Китайские сериалы"),
    ("1939", "TVForeign", "|- Японские сериалы"),
    ("2412", "TVForeign", "|- Сериалы Таиланда, Индонезии, Сингапура"),
    ("2102", "TVForeign", "|- VMV и др. ролики"),
    ("19", "TVDocumentary", "СМИ"),
    ("670", "TVDocumentary", "Вера и религия"),
    ("1475", "TVDocumentary", "|- [Видео Религия] Христианство"),
    ("2107", "TVDocumentary", "|- [Видео Религия] Ислам"),
    (
        "1453",
        "TVDocumentary",
        "|- [Видео Религия] Культы и новые религиозные движения",
    ),
    (
        "294",
        "TVDocumentary",
        "|- [Видео Религия] Религии Индии, Тибета и Восточной Азии",
    ),
    ("46", "TVDocumentary", "Документальные фильмы и телепередачи"),
    ("103", "TVDocumentary", "|- Документальные (DVD)"),
    ("671", "TVDocumentary", "|- [Док] Биографии. Личности и кумиры"),
    ("2177", "TVDocumentary", "|- [Док] Кинематограф и мультипликация"),
    ("656", "TVDocumentary", "|- [Док] Мастера искусств Театра и Кино"),
    ("2538", "TVDocumentary", "|- [Док] Искусство, история искусств"),
    ("2159", "TVDocumentary", "|- [Док] Музыка"),
    ("251", "TVDocumentary", "|- [Док] Криминальная документалистика"),
    (
        "98",
        "TVDocumentary",
        "|- [Док] Тайны века / Спецслужбы / Теории Заговоров",
    ),
    ("97", "TVDocumentary", "|- [Док] Военное дело"),
    ("851", "TVDocumentary", "|- [Док] Вторая мировая война"),
    (
        "2178",
        "TVDocumentary",
        "|- [Док] Аварии / Катастрофы / Катаклизмы",
    ),
    ("821", "TVDocumentary", "|- [Док] Авиация"),
    ("2076", "TVDocumentary", "|- [Док] Космос"),
    ("56", "TVDocumentary", "|- [Док] Научно-популярные фильмы"),
    ("2123", "TVDocumentary", "|- [Док] Флора и фауна"),
    ("876", "TVDocumentary", "|- [Док] Путешествия и туризм"),
    ("2139", "TVDocumentary", "|- [Док] Медицина"),
    ("2380", "TVDocumentary", "|- [Док] Социальные ток-шоу"),
    (
        "1467",
        "TVDocumentary",
        "|- [Док] Информационно-аналитические и общественно-политические передачи",
    ),
    ("1469", "TVDocumentary", "|- [Док] Архитектура и строительство"),
    ("672", "TVDocumentary", "|- [Док] Всё о доме, быте и дизайне"),
    ("249", "TVDocumentary", "|- [Док] BBC"),
    ("552", "TVDocumentary", "|- [Док] Discovery"),
    ("500", "TVDocumentary", "|- [Док] National Geographic"),
    (
        "2112",
        "TVDocumentary",
        "|- [Док] История: Древний мир / Античность / Средневековье",
    ),
    (
        "1327",
        "TVDocumentary",
        "|- [Док] История: Новое и Новейшее время",
    ),
    ("1468", "TVDocumentary", "|- [Док] Эпоха СССР"),
    (
        "1280",
        "TVDocumentary",
        "|- [Док] Битва экстрасенсов / Теория невероятности / Искатели / Галилео",
    ),
    (
        "752",
        "TVDocumentary",
        "|- [Док] Русские сенсации / Программа Максимум / Профессия репортёр",
    ),
    ("1114", "TVDocumentary", "|- [Док] Паранормальные явления"),
    ("2168", "TVDocumentary", "|- [Док] Альтернативная история и наука"),
    ("2160", "TVDocumentary", "|- [Док] Внежанровая документалистика"),
    ("2176", "TVDocumentary", "|- [Док] Разное / некондиция"),
    ("314", "TVDocumentary", "Документальные (HD Video)"),
    (
        "2323",
        "TVDocumentary",
        "|- Информационно-аналитические и общественно-политические (HD Video)",
    ),
    (
        "1278",
        "TVDocumentary",
        "|- Биографии. Личности и кумиры (HD Video)",
    ),
    ("1281", "TVDocumentary", "|- Военное дело (HD Video)"),
    (
        "2110",
        "TVDocumentary",
        "|- Естествознание, наука и техника (HD Video)",
    ),
    ("979", "TVDocumentary", "|- Путешествия и туризм (HD Video)"),
    ("2169", "TVDocumentary", "|- Флора и фауна (HD Video)"),
    ("2166", "TVDocumentary", "|- История (HD Video)"),
    (
        "2164",
        "TVDocumentary",
        "|- BBC, Discovery, National Geographic, History Channel, Netflix (HD Video)",
    ),
    (
        "2163",
        "TVDocumentary",
        "|- Криминальная документалистика (HD Video)",
    ),
    (
        "85",
        "TVDocumentary",
        "|- Некондиционное видео - Документальные (HD Video)",
    ),
    (
        "24",
        "TVDocumentary",
        "Развлекательные телепередачи и шоу, приколы и юмор",
    ),
    (
        "1959",
        "TVOther",
        "|- [Видео Юмор] Интеллектуальные игры и викторины",
    ),
    (
        "939",
        "TVOther",
        "|- [Видео Юмор] Реалити и ток-шоу / номинации / показы",
    ),
    ("1481", "TVOther", "|- [Видео Юмор] Детские телешоу"),
    ("113", "TVOther", "|- [Видео Юмор] КВН"),
    ("115", "TVOther", "|- [Видео Юмор] Пост КВН"),
    (
        "882",
        "TVOther",
        "|- [Видео Юмор] Кривое Зеркало / Городок / В Городке",
    ),
    ("1482", "TVOther", "|- [Видео Юмор] Ледовые шоу"),
    ("393", "TVOther", "|- [Видео Юмор] Музыкальные шоу"),
    ("1569", "TVOther", "|- [Видео Юмор] Званый ужин"),
    ("373", "TVOther", "|- [Видео Юмор] Хорошие Шутки"),
    ("1186", "TVOther", "|- [Видео Юмор] Вечерний Квартал"),
    (
        "137",
        "TVOther",
        "|- [Видео Юмор] Фильмы со смешным переводом (пародии)",
    ),
    ("2537", "TVOther", "|- [Видео Юмор] Stand-up comedy"),
    ("532", "TVOther", "|- [Видео Юмор] Украинские Шоу"),
    (
        "827",
        "TVOther",
        "|- [Видео Юмор] Танцевальные шоу, концерты, выступления",
    ),
    ("1484", "TVOther", "|- [Видео Юмор] Цирк"),
    ("1485", "TVOther", "|- [Видео Юмор] Школа злословия"),
    ("114", "TVOther", "|- [Видео Юмор] Сатирики и юмористы"),
    ("1332", "TVOther", "|- Юмористические аудиопередачи"),
    ("1495", "TVOther", "|- Аудио и видео ролики (Приколы и юмор)"),
    ("926", "TVOther", "XXV Зимние Олимпийские игры 2026"),
    ("1311", "TVOther", "|- Биатлон"),
    ("2171", "TVOther", "|- Лыжные гонки"),
    (
        "2455",
        "TVOther",
        "|- Горные лыжи. Сноубординг. Фристайл. Прыжки на лыжах с трамплина.Лы..",
    ),
    (
        "1434",
        "TVOther",
        "|- Конькобежный спорт. Шорт-трек. Бобслей. Санный спорт. Скелетон ",
    ),
    ("1339", "TVOther", "|- Фигурное катание "),
    ("922", "TVOther", "|- Хоккей"),
    ("918", "TVOther", "|- Керлинг"),
    ("1315", "TVOther", "XXIV Зимние Олимпийские игры 2022"),
    (
        "1336",
        "TVOther",
        "|- Биатлон.Лыжные гонки.Прыжки с трамп.Двоеборье.Горные лыжи.Сноуборд..",
    ),
    (
        "2350",
        "TVOther",
        "|- Конькобежный спорт. Шорт-трек. Бобслей. Санный спорт. Скелетон",
    ),
    ("1472", "TVOther", "|- Фигурное катание "),
    ("2068", "TVOther", "|- Хоккей"),
    ("2016", "TVOther", "|- Керлинг"),
    ("1346", "TVOther", "XXXIII Летние Олимпийские игры 2024"),
    (
        "2493",
        "TVSport",
        "|- Легкая атлетика. Плавание. Прыжки в воду. Синхронное плавание. Гимнастика",
    ),
    (
        "2103",
        "TVSport",
        "|- Велоспорт. Академическая гребля. Гребля на байдарках и каноэ",
    ),
    (
        "2485",
        "TVSport",
        "|- Футбол. Баскетбол. Волейбол. Гандбол. Водное поло. Регби. Хоккей на траве",
    ),
    ("2479", "TVSport", "|- Теннис. Настольный теннис. Бадминтон"),
    (
        "2089",
        "TVSport",
        "|- Фехтование. Стрельба. Стрельба из лука. Современное пятиборье",
    ),
    (
        "2338",
        "TVSport",
        "|- Бокс. Борьба Вольная и Греко-римская. Дзюдо. Карате. Тхэквондо",
    ),
    ("927", "TVSport", "|- Другие виды спорта"),
    ("1392", "TVSport", "XXXII Летние Олимпийские игры 2020"),
    (
        "2475",
        "TVSport",
        "|- Легкая атлетика. Плавание. Прыжки в воду. Синхронное плавание",
    ),
    (
        "2113",
        "TVSport",
        "|- Гимнастика. Прыжки на батуте. Фехтование. Стрельба. Современное пятиборье",
    ),
    (
        "2482",
        "TVSport",
        "|- Велоспорт. Академическая гребля. Гребля на байдарках и каноэ",
    ),
    (
        "2522",
        "TVSport",
        "|- Бокс. Борьба Вольная и Греко-римская. Дзюдо. Карате. Тхэквондо",
    ),
    (
        "2486",
        "TVSport",
        "|- Футбол. Баскетбол. Волейбол. Гандбол. Водное поло. Регби. Хоккей на траве",
    ),
    ("1794", "TVSport", "|- Другие виды спорта"),
    ("255", "TVSport", "Спортивные турниры, фильмы и передачи"),
    ("256", "TVSport", "|- Автоспорт"),
    ("1986", "TVSport", "|- Мотоспорт"),
    ("660", "TVSport", "|- Формула-1 (2026)"),
    ("1551", "TVSport", "|- Формула-1 (2012-2025)"),
    ("626", "TVSport", "|- Формула 1 (до 2011 вкл.)"),
    ("262", "TVSport", "|- Велоспорт"),
    ("1326", "TVSport", "|- Волейбол/Гандбол"),
    ("978", "TVSport", "|- Бильярд"),
    ("1287", "TVSport", "|- Покер"),
    ("1188", "TVSport", "|- Бодибилдинг/Силовые виды спорта"),
    ("1667", "TVSport", "|- Бокс"),
    ("1675", "TVSport", "|- Классические единоборства"),
    ("257", "TVSport", "|- Смешанные единоборства и K-1"),
    ("875", "TVSport", "|- Американский футбол"),
    ("263", "TVSport", "|- Регби"),
    ("2073", "TVSport", "|- Бейсбол"),
    ("550", "TVSport", "|- Теннис"),
    ("2124", "TVSport", "|- Бадминтон/Настольный теннис"),
    ("1470", "TVSport", "|- Гимнастика/Соревнования по танцам"),
    ("528", "TVSport", "|- Лёгкая атлетика/Водные виды спорта"),
    ("486", "TVSport", "|- Зимние виды спорта"),
    ("854", "TVSport", "|- Фигурное катание"),
    ("2079", "TVSport", "|- Биатлон"),
    ("260", "TVSport", "|- Экстрим"),
    ("1319", "TVSport", "|- Спорт (видео)"),
    ("1608", "TVSport", "⚽ Футбол"),
    ("2294", "TVSport", "|- UHDTV"),
    ("2545", "TVSport", "|- Клубный Чемпионат Мира 2025"),
    ("2147", "TVSport", "|- Чемпионат Мира 2026 (финальный турнир)"),
    ("1693", "TVSport", "|- Чемпионат Мира 2026 (отбор)"),
    ("136", "TVSport", "|- Чемпионат Европы 2024 (финальный турнир)"),
    (
        "2532",
        "TVSport",
        "|- Чемпионат Европы 2020 [2021] (финальный турнир)",
    ),
    ("592", "TVSport", "|- Лига Наций"),
    ("1229", "TVSport", "|- Чемпионат Мира 2022"),
    ("2533", "TVSport", "|- Чемпионат Мира 2018 (игры)"),
    (
        "1952",
        "TVSport",
        "|- Чемпионат Мира 2018 (обзорные передачи, документалистика)",
    ),
    ("1621", "TVSport", "|- Чемпионаты Мира"),
    ("1668", "TVSport", "|- Россия 2025-2026"),
    ("2075", "TVSport", "|- Россия 2024-2025"),
    ("1613", "TVSport", "|- Россия/СССР"),
    ("1614", "TVSport", "|- Англия"),
    ("1623", "TVSport", "|- Испания"),
    ("1615", "TVSport", "|- Италия"),
    ("1630", "TVSport", "|- Германия"),
    ("2425", "TVSport", "|- Франция"),
    ("2514", "TVSport", "|- Украина"),
    ("1616", "TVSport", "|- Другие национальные чемпионаты и кубки"),
    ("2014", "TVSport", "|- Международные турниры"),
    ("1491", "TVSport", "|- Еврокубки 2025-2026"),
    ("1442", "TVSport", "|- Еврокубки 2024-2025"),
    ("1987", "TVSport", "|- Еврокубки 2011-2024"),
    ("1617", "TVSport", "|- Еврокубки"),
    ("1620", "TVSport", "|- Чемпионаты Европы"),
    ("1998", "TVSport", "|- Товарищеские турниры и матчи"),
    (
        "1343",
        "TVSport",
        "|- Обзорные и аналитические передачи 2018-2025",
    ),
    ("751", "TVSport", "|- Обзорные и аналитические передачи"),
    ("497", "TVSport", "|- Документальные фильмы (футбол)"),
    ("1697", "TVSport", "|- Мини-футбол/Пляжный футбол"),
    ("2004", "TVSport", "🏀 Баскетбол"),
    ("2001", "TVSport", "|- Международные соревнования"),
    ("2002", "TVSport", "|- NBA / NCAA (до 2000 г.)"),
    ("283", "TVSport", "|- NBA / NCAA (2000-2010 гг.)"),
    ("1997", "TVSport", "|- NBA / NCAA (2010-2026 гг.)"),
    ("2003", "TVSport", "|- Европейский клубный баскетбол"),
    ("2009", "TVSport", "🏒 Хоккей"),
    ("2010", "TVSport", "|- Хоккей с мячом / Бенди"),
    ("2006", "TVSport", "|- Международные турниры"),
    ("2007", "TVSport", "|- КХЛ"),
    ("2005", "TVSport", "|- НХЛ (до 2011/12)"),
    ("259", "TVSport", "|- НХЛ (с 2013)"),
    ("2008", "TVSport", "|- СССР - Канада"),
    ("126", "TVSport", "|- Документальные фильмы и аналитика"),
    ("845", "TVSport", "Рестлинг"),
    ("343", "TVSport", "|- Professional Wrestling"),
    ("2111", "TVSport", "|- Independent Wrestling"),
    ("1527", "TVSport", "|- International Wrestling"),
    ("2069", "TVSport", "|- Oldschool Wrestling"),
    ("1323", "TVSport", "|- Documentary Wrestling"),
    ("1411", "Books", "|- Сканирование, обработка сканов"),
    ("21", "Books", "Книги и журналы (общий раздел)"),
    ("2157", "Books", "|- Кино, театр, ТВ, мультипликация, цирк"),
    ("765", "Books", "|- Рисунок, графический дизайн"),
    ("2019", "Books", "|- Фото и видеосъемка"),
    ("31", "BooksMags", "|- Журналы и газеты (общий раздел)"),
    ("1427", "Books", "|- Эзотерика, гадания, магия, фен-шуй"),
    ("2422", "Books", "|- Астрология"),
    ("2195", "Books", "|- Красота. Уход. Домоводство"),
    ("2521", "Books", "|- Мода. Стиль. Этикет"),
    ("2223", "Books", "|- Путешествия и туризм"),
    ("2447", "Books", "|- Знаменитости и кумиры"),
    ("39", "Books", "|- Разное (книги)"),
    (
        "2086",
        "Books",
        "|- Самиздат, статьи из журналов, фрагменты книг, любительские переводы",
    ),
    ("1101", "Books", "Для детей, родителей и учителей"),
    (
        "745",
        "Books",
        "|- Учебная литература для детского сада и начальной школы (до 4 класса)",
    ),
    (
        "1689",
        "Books",
        "|- Учебная литература для старших классов (5-11 класс)",
    ),
    ("2336", "Books", "|- Учителям и педагогам"),
    (
        "2337",
        "Books",
        "|- Научно-популярная и познавательная литература (для детей)",
    ),
    ("1353", "Books", "|- Досуг и творчество"),
    ("1400", "Books", "|- Воспитание и развитие"),
    (
        "1415",
        "Books",
        "|- Худ. лит-ра для дошкольников и младших классов",
    ),
    ("2046", "Books", "|- Худ. лит-ра для средних и старших классов"),
    ("1802", "Books", "Спорт, физическая культура, боевые искусства"),
    ("2189", "Books", "|- Футбол (книги и журналы)"),
    ("2190", "Books", "|- Хоккей (книги и журналы)"),
    ("2443", "Books", "|- Игровые виды спорта"),
    (
        "1477",
        "Books",
        "|- Легкая атлетика. Плавание. Гимнастика. Тяжелая атлетика. Гребля",
    ),
    ("669", "Books", "|- Автоспорт. Мотоспорт. Велоспорт"),
    ("2196", "Books", "|- Шахматы. Шашки"),
    ("2056", "Books", "|- Боевые искусства, единоборства"),
    ("1436", "Books", "|- Экстрим (книги)"),
    ("2191", "Books", "|- Физкультура, фитнес, бодибилдинг"),
    ("2477", "Books", "|- Спортивная пресса"),
    ("1680", "Books", "Гуманитарные науки"),
    ("1684", "Books", "|- Искусствоведение. Культурология"),
    ("2446", "Books", "|- Фольклор. Эпос. Мифология"),
    ("2524", "Books", "|- Литературоведение"),
    ("2525", "Books", "|- Лингвистика"),
    ("995", "Books", "|- Философия"),
    ("2022", "Books", "|- Политология"),
    ("2471", "Books", "|- Социология"),
    ("2375", "Books", "|- Публицистика, журналистика"),
    ("764", "Books", "|- Бизнес, менеджмент"),
    ("1685", "Books", "|- Маркетинг"),
    ("1688", "Books", "|- Экономика"),
    ("2472", "Books", "|- Финансы"),
    ("1687", "Books", "|- Юридические науки. Право. Криминалистика"),
    ("2020", "Books", "Исторические науки"),
    ("1349", "Books", "|- Методология и философия исторической науки"),
    ("1967", "Books", "|- Исторические источники (книги, периодика)"),
    ("1341", "Books", "|- Исторические источники (документы)"),
    ("2049", "Books", "|- Исторические персоны"),
    ("1681", "Books", "|- Альтернативные исторические теории"),
    ("2319", "Books", "|- Археология"),
    ("2434", "Books", "|- Древний мир. Античность"),
    ("1683", "Books", "|- Средние века"),
    ("2444", "Books", "|- История Нового и Новейшего времени"),
    ("2427", "Books", "|- История Европы"),
    ("2452", "Books", "|- История Азии и Африки"),
    ("2445", "Books", "|- История Америки, Австралии, Океании"),
    ("2435", "Books", "|- История России"),
    ("667", "Books", "|- История России до 1917 года"),
    ("2436", "Books", "|- Эпоха СССР"),
    ("1335", "Books", "|- История России после 1991 года"),
    ("2453", "Books", "|- История стран бывшего СССР"),
    ("2320", "Books", "|- Этнография, антропология"),
    ("1801", "Books", "|- Международные отношения. Дипломатия"),
    (
        "2023",
        "BooksTechnical",
        "Точные, естественные и инженерные науки",
    ),
    ("2024", "BooksTechnical", "|- Авиация / Космонавтика"),
    ("2026", "BooksTechnical", "|- Физика"),
    ("2192", "BooksTechnical", "|- Астрономия"),
    ("2027", "BooksTechnical", "|- Биология / Экология"),
    ("295", "BooksTechnical", "|- Химия / Биохимия"),
    ("2028", "BooksTechnical", "|- Математика"),
    ("2029", "BooksTechnical", "|- География / Геология / Геодезия"),
    ("1325", "BooksTechnical", "|- Электроника / Радио"),
    (
        "2386",
        "BooksTechnical",
        "|- Схемы и сервис-мануалы (оригинальная документация)",
    ),
    (
        "2031",
        "BooksTechnical",
        "|- Архитектура / Строительство / Инженерные сети / Ландшафтный дизайн",
    ),
    ("2030", "BooksTechnical", "|- Машиностроение"),
    (
        "2526",
        "BooksTechnical",
        "|- Сварка / Пайка / Неразрушающий контроль",
    ),
    ("2527", "BooksTechnical", "|- Автоматизация / Робототехника"),
    ("2254", "BooksTechnical", "|- Металлургия / Материаловедение"),
    ("2376", "BooksTechnical", "|- Механика, сопротивление материалов"),
    ("2054", "BooksTechnical", "|- Энергетика / электротехника"),
    (
        "770",
        "BooksTechnical",
        "|- Нефтяная, газовая и химическая промышленность",
    ),
    (
        "2476",
        "BooksTechnical",
        "|- Сельское хозяйство и пищевая промышленность",
    ),
    ("2494", "BooksTechnical", "|- Железнодорожное дело"),
    ("1528", "BooksTechnical", "|- Нормативная документация"),
    (
        "2032",
        "BooksTechnical",
        "|- Журналы: научные, научно-популярные, радио и др.",
    ),
    ("919", "Books", "Ноты и Музыкальная литература"),
    ("944", "Books", "|- Академическая музыка (Ноты и Media CD)"),
    ("980", "Books", "|- Другие направления (Ноты, табулатуры)"),
    ("946", "Books", "|- Самоучители и Школы"),
    ("977", "Books", "|- Песенники (Songbooks)"),
    ("2074", "Books", "|- Музыкальная литература и Теория"),
    ("2349", "Books", "|- Музыкальные журналы"),
    ("768", "Books", "Военное дело"),
    ("2099", "Books", "|- Милитария"),
    ("2021", "Books", "|- Военная история"),
    ("2437", "Books", "|- История Второй мировой войны"),
    ("1337", "Books", "|- Биографии и мемуары военных деятелей"),
    ("1447", "Books", "|- Военная техника"),
    ("2468", "Books", "|- Стрелковое оружие"),
    ("2469", "Books", "|- Учебно-методическая литература"),
    ("2470", "Books", "|- Спецслужбы мира"),
    ("1686", "Books", "Вера и религия"),
    ("2215", "Books", "|- Христианство"),
    ("2216", "Books", "|- Ислам"),
    ("2546", "Books", "|- Иудаизм"),
    ("2217", "Books", "|- Религии Индии, Тибета и Восточной Азии"),
    (
        "2218",
        "Books",
        "|- Нетрадиционные религиозные, духовные и мистические учения",
    ),
    ("2252", "Books", "|- Религиоведение. История Религии"),
    ("2543", "Books", "|- Атеизм. Научный атеизм"),
    ("767", "Books", "Психология"),
    ("2515", "Books", "|- Общая и прикладная психология"),
    ("2516", "Books", "|- Психотерапия и консультирование"),
    ("2517", "Books", "|- Психодиагностика и психокоррекция"),
    ("2518", "Books", "|- Социальная психология и психология отношений"),
    ("2519", "Books", "|- Тренинг и коучинг"),
    ("2520", "Books", "|- Саморазвитие и самосовершенствование"),
    ("1696", "Books", "|- Популярная психология"),
    ("2253", "Books", "|- Сексология. Взаимоотношения полов (18+)"),
    ("2033", "Books", "Коллекционирование, увлечения и хобби"),
    (
        "1412",
        "Books",
        "|- Коллекционирование и вспомогательные ист. дисциплины",
    ),
    ("1446", "Books", "|- Вышивание"),
    ("753", "Books", "|- Вязание"),
    ("2037", "Books", "|- Шитье, пэчворк"),
    ("2224", "Books", "|- Кружевоплетение"),
    (
        "2194",
        "Books",
        "|- Бисероплетение. Ювелирика. Украшения из проволоки.",
    ),
    ("2418", "Books", "|- Бумажный арт"),
    (
        "1410",
        "Books",
        "|- Другие виды декоративно-прикладного искусства",
    ),
    ("2034", "Books", "|- Домашние питомцы и аквариумистика"),
    ("2433", "Books", "|- Охота и рыбалка"),
    ("1961", "Books", "|- Кулинария (книги)"),
    ("2432", "Books", "|- Кулинария (газеты и журналы)"),
    ("565", "Books", "|- Моделизм"),
    ("1523", "Books", "|- Приусадебное хозяйство / Цветоводство"),
    (
        "1575",
        "Books",
        "|- Ремонт, частное строительство, дизайн интерьеров",
    ),
    ("1520", "Books", "|- Деревообработка"),
    ("2424", "Books", "|- Настольные игры"),
    ("769", "Books", "|- Прочие хобби и игры"),
    ("2038", "Books", "Художественная литература"),
    ("2043", "Books", "|- Русская литература"),
    ("2042", "Books", "|- Зарубежная литература (до 1900 г.)"),
    ("2041", "Books", "|- Зарубежная литература (XX и XXI век)"),
    ("2044", "Books", "|- Детектив, боевик"),
    ("2039", "Books", "|- Женский роман"),
    ("2045", "Books", "|- Отечественная фантастика / фэнтези / мистика"),
    ("2080", "Books", "|- Зарубежная фантастика / фэнтези / мистика"),
    ("2047", "Books", "|- Приключения"),
    ("2193", "Books", "|- Литературные журналы"),
    ("1037", "Books", "|- Самиздат и книги, изданные за счет авторов"),
    ("1418", "BooksTechnical", "Компьютерная литература"),
    ("1422", "BooksTechnical", "|- Программы от Microsoft"),
    ("1423", "BooksTechnical", "|- Другие программы"),
    (
        "1424",
        "BooksTechnical",
        "|- Mac OS; Linux, FreeBSD и прочие *NIX",
    ),
    ("1445", "BooksTechnical", "|- СУБД"),
    ("1425", "BooksTechnical", "|- Веб-дизайн и программирование"),
    ("1426", "BooksTechnical", "|- Программирование (книги)"),
    ("1428", "BooksTechnical", "|- Графика, обработка видео"),
    ("1429", "BooksTechnical", "|- Сети / VoIP"),
    ("1430", "BooksTechnical", "|- Хакинг и безопасность"),
    ("1431", "BooksTechnical", "|- Железо (книги о ПК)"),
    (
        "1433",
        "BooksTechnical",
        "|- Инженерные и научные программы (книги)",
    ),
    (
        "1432",
        "BooksTechnical",
        "|- Компьютерные журналы и приложения к ним",
    ),
    (
        "2202",
        "BooksTechnical",
        "|- Дисковые приложения к игровым журналам",
    ),
    ("862", "BooksComics", "Комиксы, манга, ранобэ"),
    ("2461", "BooksComics", "|- Комиксы на русском языке"),
    ("2462", "BooksComics", "|- Комиксы издательства Marvel"),
    ("2463", "BooksComics", "|- Комиксы издательства DC"),
    ("2464", "BooksComics", "|- Комиксы других издательств"),
    ("2473", "BooksComics", "|- Комиксы на других языках"),
    ("281", "BooksComics", "|- Манга (на русском языке)"),
    ("2465", "BooksComics", "|- Манга (на иностранных языках)"),
    ("2458", "BooksComics", "|- Ранобэ"),
    ("2048", "BooksOther", "Коллекции книг и библиотеки"),
    (
        "1238",
        "BooksOther",
        "|- Библиотеки (зеркала сетевых библиотек/коллекций)",
    ),
    ("2055", "BooksOther", "|- Тематические коллекции (подборки)"),
    ("754", "BooksOther", "|- Многопредметные коллекции (подборки)"),
    ("2114", "BooksEBook", "Мультимедийные и интерактивные издания"),
    ("2438", "BooksEBook", "|- Мультимедийные энциклопедии"),
    (
        "2439",
        "BooksEBook",
        "|- Интерактивные обучающие и развивающие материалы",
    ),
    ("2440", "BooksEBook", "|- Обучающие издания для детей"),
    ("2441", "BooksEBook", "|- Кулинария. Цветоводство. Домоводство"),
    ("2442", "BooksEBook", "|- Культура. Искусство. История"),
    ("2125", "Books", "Медицина и здоровье"),
    ("2133", "Books", "|- Клиническая медицина до 1980 года"),
    ("2130", "Books", "|- Клиническая медицина с 1980 по 2000 год"),
    ("2313", "Books", "|- Клиническая медицина после 2000 года"),
    (
        "2528",
        "Books",
        "|- Научная медицинская периодика (газеты и журналы)",
    ),
    ("2129", "Books", "|- Медико-биологические науки"),
    ("2141", "Books", "|- Фармация и фармакология"),
    (
        "2314",
        "Books",
        "|- Популярная медицинская периодика (газеты и журналы)",
    ),
    (
        "2132",
        "Books",
        "|- Нетрадиционная, народная медицина и популярные книги о здоровье",
    ),
    ("2131", "Books", "|- Ветеринария, разное"),
    ("2362", "BooksEBook", "Иностранные языки для взрослых"),
    ("1265", "BooksEBook", "|- Английский язык (для взрослых)"),
    ("1266", "BooksEBook", "|- Немецкий язык"),
    ("1267", "BooksEBook", "|- Французский язык"),
    ("1358", "BooksEBook", "|- Испанский язык"),
    ("2363", "BooksEBook", "|- Итальянский язык"),
    ("734", "BooksEBook", "|- Финский язык"),
    ("1268", "BooksEBook", "|- Другие европейские языки"),
    ("1673", "BooksEBook", "|- Арабский язык"),
    ("1269", "BooksEBook", "|- Китайский язык"),
    ("1270", "BooksEBook", "|- Японский язык"),
    ("1275", "BooksEBook", "|- Другие восточные языки"),
    ("2364", "BooksEBook", "|- Русский язык как иностранный"),
    ("1276", "BooksEBook", "|- Мультиязычные сборники и курсы"),
    ("2094", "BooksEBook", "|- LIM-курсы"),
    ("1274", "BooksEBook", "|- Разное (иностранные языки)"),
    ("1264", "BooksEBook", "Иностранные языки для детей"),
    ("2358", "BooksEBook", "|- Английский язык (для детей)"),
    ("2359", "BooksEBook", "|- Другие европейские языки (для детей)"),
    ("2360", "BooksEBook", "|- Восточные языки (для детей)"),
    ("2361", "BooksEBook", "|- Школьные учебники, ЕГЭ, ОГЭ"),
    ("2057", "BooksEBook", "Художественная литература (ин.языки)"),
    (
        "2355",
        "BooksEBook",
        "|- Художественная литература на английском языке",
    ),
    (
        "2474",
        "BooksEBook",
        "|- Художественная литература на французском языке",
    ),
    (
        "2356",
        "BooksEBook",
        "|- Художественная литература на других европейских языках",
    ),
    (
        "2357",
        "BooksEBook",
        "|- Художественная литература на восточных языках",
    ),
    ("2413", "AudioAudiobook", "Аудиокниги на иностранных языках"),
    ("1501", "AudioAudiobook", "|- Аудиокниги на английском языке"),
    ("1580", "AudioAudiobook", "|- Аудиокниги на немецком языке"),
    (
        "525",
        "AudioAudiobook",
        "|- Аудиокниги на других иностранных языках",
    ),
    ("610", "BooksOther", "Видеоуроки и обучающие интерактивные DVD"),
    ("1568", "BooksOther", "|- Кулинария"),
    ("1542", "BooksOther", "|- Спорт"),
    ("2335", "BooksOther", "|- Фитнес - Кардио-Силовые Тренировки"),
    ("1544", "BooksOther", "|- Фитнес - Разум и Тело"),
    ("1546", "BooksOther", "|- Бодибилдинг"),
    ("1549", "BooksOther", "|- Оздоровительные практики"),
    ("1597", "BooksOther", "|- Йога"),
    ("1552", "BooksOther", "|- Видео- и фотосъёмка"),
    ("1550", "BooksOther", "|- Уход за собой"),
    ("1553", "BooksOther", "|- Рисование"),
    ("1554", "BooksOther", "|- Игра на гитаре"),
    ("617", "BooksOther", "|- Ударные инструменты"),
    ("1555", "BooksOther", "|- Другие музыкальные инструменты"),
    ("2017", "BooksOther", "|- Игра на бас-гитаре"),
    ("1257", "BooksOther", "|- Бальные танцы"),
    ("1258", "BooksOther", "|- Танец живота"),
    ("2208", "BooksOther", "|- Уличные и клубные танцы"),
    ("677", "BooksOther", "|- Танцы, разное"),
    ("1255", "BooksOther", "|- Охота"),
    ("1479", "BooksOther", "|- Рыболовство и подводная охота"),
    ("1261", "BooksOther", "|- Фокусы и трюки"),
    ("614", "BooksOther", "|- Образование"),
    ("1583", "BooksOther", "|- Финансы"),
    ("1259", "BooksOther", "|- Продажи, бизнес"),
    ("2065", "BooksOther", "|- Беременность, роды, материнство"),
    ("1254", "BooksOther", "|- Учебные видео для детей"),
    ("1260", "BooksOther", "|- Психология"),
    ("2209", "BooksOther", "|- Эзотерика, саморазвитие"),
    ("2210", "BooksOther", "|- Пикап, знакомства"),
    ("1547", "BooksOther", "|- Строительство, ремонт и дизайн"),
    ("1548", "BooksOther", "|- Дерево- и металлообработка"),
    ("2211", "BooksOther", "|- Растения и животные"),
    ("1596", "BooksOther", "|- Хобби и рукоделие"),
    ("2135", "BooksOther", "|- Медицина и стоматология"),
    ("2140", "BooksOther", "|- Психотерапия и клиническая психология"),
    ("2136", "BooksOther", "|- Массаж"),
    ("2138", "BooksOther", "|- Здоровье"),
    ("615", "BooksOther", "|- Разное"),
    ("1581", "BooksOther", "Боевые искусства (Видеоуроки)"),
    ("1590", "BooksOther", "|- Айкидо и айки-дзюцу"),
    ("1587", "BooksOther", "|- Вин чун"),
    ("1594", "BooksOther", "|- Джиу-джитсу"),
    ("1591", "BooksOther", "|- Дзюдо и самбо"),
    ("1588", "BooksOther", "|- Каратэ"),
    ("1585", "BooksOther", "|- Работа с оружием"),
    ("1586", "BooksOther", "|- Русский стиль"),
    ("2078", "BooksOther", "|- Рукопашный бой"),
    ("1929", "BooksOther", "|- Смешанные стили"),
    ("1593", "BooksOther", "|- Ударные стили"),
    ("1592", "BooksOther", "|- Ушу"),
    ("1595", "BooksOther", "|- Разное"),
    (
        "1556",
        "BooksTechnical",
        "Компьютерные видеоуроки и обучающие интерактивные DVD",
    ),
    (
        "2539",
        "BooksTechnical",
        "|- Machine/Deep Learning, Neural Networks",
    ),
    ("1560", "BooksTechnical", "|- Компьютерные сети и безопасность"),
    ("1991", "BooksTechnical", "|- Devops"),
    ("1561", "BooksTechnical", "|- ОС и серверные программы Microsoft"),
    ("1653", "BooksTechnical", "|- Офисные программы Microsoft"),
    ("1570", "BooksTechnical", "|- ОС и программы семейства UNIX"),
    ("1654", "BooksTechnical", "|- Adobe Photoshop"),
    ("1655", "BooksTechnical", "|- Autodesk Maya"),
    ("1656", "BooksTechnical", "|- Autodesk 3ds Max"),
    ("1930", "BooksTechnical", "|- Autodesk Softimage (XSI)"),
    ("1931", "BooksTechnical", "|- ZBrush"),
    ("1932", "BooksTechnical", "|- Flash, Flex и ActionScript"),
    ("1562", "BooksTechnical", "|- 2D-графика"),
    ("1563", "BooksTechnical", "|- 3D-графика"),
    (
        "1626",
        "BooksTechnical",
        "|- Инженерные и научные программы (видеоуроки)",
    ),
    ("1564", "BooksTechnical", "|- Web-дизайн"),
    ("1545", "BooksTechnical", "|- WEB, SMM, SEO, интернет-маркетинг"),
    ("1565", "BooksTechnical", "|- Программирование (видеоуроки)"),
    ("1559", "BooksTechnical", "|- Программы для Mac OS"),
    ("1566", "BooksTechnical", "|- Работа с видео"),
    ("1573", "BooksTechnical", "|- Работа со звуком"),
    ("1567", "BooksTechnical", "|- Разное (Компьютерные видеоуроки)"),
    ("2326", "AudioAudiobook", "Радиоспектакли, история, мемуары"),
    (
        "574",
        "AudioAudiobook",
        "|- [Аудио] Радиоспектакли и литературные чтения",
    ),
    ("1036", "AudioAudiobook", "|- [Аудио] Биографии и мемуары"),
    (
        "400",
        "AudioAudiobook",
        "|- [Аудио] История, культурология, философия",
    ),
    (
        "2389",
        "AudioAudiobook",
        "Фантастика, фэнтези, мистика, ужасы, фанфики",
    ),
    (
        "2388",
        "AudioAudiobook",
        "|- [Аудио] Зарубежная фантастика, фэнтези, мистика, ужасы, фанфики",
    ),
    (
        "2387",
        "AudioAudiobook",
        "|- [Аудио] Российская фантастика, фэнтези, мистика, ужасы, фанфики",
    ),
    ("661", "AudioAudiobook", "|- [Аудио] Любовно-фантастический роман"),
    (
        "2348",
        "AudioAudiobook",
        "|- [Аудио] Сборники/разное Фантастика, фэнтези, мистика, ужасы, фанфики",
    ),
    ("2327", "AudioAudiobook", "Художественная литература"),
    ("695", "AudioAudiobook", "|- [Аудио] Поэзия"),
    ("399", "AudioAudiobook", "|- [Аудио] Зарубежная литература"),
    ("402", "AudioAudiobook", "|- [Аудио] Русская литература"),
    ("467", "AudioAudiobook", "|- [Аудио] Современные любовные романы"),
    ("490", "AudioAudiobook", "|- [Аудио] Детская литература"),
    (
        "499",
        "AudioAudiobook",
        "|- [Аудио] Зарубежные детективы, приключения, триллеры, боевики",
    ),
    (
        "2137",
        "AudioAudiobook",
        "|- [Аудио] Российские детективы, приключения, триллеры, боевики",
    ),
    (
        "2127",
        "AudioAudiobook",
        "|- [Аудио] Азиатская подростковая литература, ранобэ, веб-новеллы",
    ),
    ("2324", "AudioAudiobook", "Религии"),
    ("2325", "AudioAudiobook", "|- [Аудио] Православие"),
    ("2342", "AudioAudiobook", "|- [Аудио] Ислам"),
    ("530", "AudioAudiobook", "|- [Аудио] Другие традиционные религии"),
    (
        "2152",
        "AudioAudiobook",
        "|- [Аудио] Нетрадиционные религиозно-философские учения",
    ),
    ("2328", "AudioAudiobook", "Прочая литература"),
    ("1350", "AudioAudiobook", "|- [Аудио] Книги по медицине"),
    (
        "403",
        "AudioAudiobook",
        "|- [Аудио] Учебная и научно-популярная литература",
    ),
    ("1279", "AudioAudiobook", "|- [Аудио] lossless-аудиокниги"),
    ("716", "AudioAudiobook", "|- [Аудио] Бизнес"),
    ("2165", "AudioAudiobook", "|- [Аудио] Разное"),
    ("401", "AudioAudiobook", "|- [Аудио] Некондиционные раздачи"),
    ("1964", "Books", "Ремонт и эксплуатация транспортных средств"),
    ("1973", "Books", "|- Оригинальные каталоги по подбору запчастей"),
    ("1974", "Books", "|- Неоригинальные каталоги по подбору запчастей"),
    ("1975", "Books", "|- Программы по диагностике и ремонту"),
    ("1976", "Books", "|- Тюнинг, чиптюнинг, настройка"),
    (
        "1977",
        "Books",
        "|- Книги по ремонту/обслуживанию/эксплуатации ТС",
    ),
    (
        "1203",
        "Books",
        "|- Мультимедийки по ремонту/обслуживанию/эксплуатации ТС",
    ),
    ("1978", "Books", "|- Учет, утилиты и прочее"),
    ("1979", "Books", "|- Виртуальная автошкола"),
    ("1980", "Books", "|- Видеоуроки по вождению транспортных средств"),
    ("1981", "Books", "|- Видеоуроки по ремонту транспортных средств"),
    ("1970", "Books", "|- Журналы по авто/мото"),
    ("334", "Books", "|- Водный транспорт"),
    ("1202", "TVDocumentary", "Фильмы и передачи по авто/мото"),
    ("1985", "TVDocumentary", "|- Документальные/познавательные фильмы"),
    ("1982", "TVOther", "|- Развлекательные передачи"),
    ("2151", "TVDocumentary", "|- Top Gear/Топ Гир"),
    ("1983", "TVDocumentary", "|- Тест драйв/Обзоры/Автосалоны"),
    ("1984", "TVDocumentary", "|- Тюнинг/форсаж"),
    ("409", "Audio", "Классическая и современная академическая музыка"),
    (
        "560",
        "AudioLossless",
        "|- Полные собрания сочинений и многодисковые издания (lossless)",
    ),
    ("794", "AudioLossless", "|- Опера (lossless)"),
    ("556", "AudioLossless", "|- Вокальная музыка (lossless)"),
    ("2307", "AudioLossless", "|- Хоровая музыка (lossless)"),
    ("557", "AudioLossless", "|- Оркестровая музыка (lossless)"),
    (
        "2308",
        "AudioLossless",
        "|- Концерт для инструмента с оркестром (lossless)",
    ),
    (
        "558",
        "AudioLossless",
        "|- Камерная инструментальная музыка (lossless)",
    ),
    (
        "793",
        "AudioLossless",
        "|- Сольная инструментальная музыка (lossless)",
    ),
    (
        "1395",
        "AudioLossless",
        "|- Духовные песнопения и музыка (lossless)",
    ),
    (
        "436",
        "AudioMP3",
        "|- Полные собрания сочинений и многодисковые издания (lossy)",
    ),
    ("2309", "AudioMP3", "|- Вокальная и хоровая музыка (lossy)"),
    ("2310", "AudioMP3", "|- Оркестровая музыка (lossy)"),
    (
        "2311",
        "AudioMP3",
        "|- Камерная и сольная инструментальная музыка (lossy)",
    ),
    (
        "969",
        "Audio",
        "|- Классика в современной обработке, Classical Crossover (lossy и lossless)",
    ),
    ("1125", "Audio", "Фольклор, Народная и Этническая музыка"),
    ("1130", "AudioMP3", "|- Восточноевропейский фолк (lossy)"),
    ("1131", "AudioLossless", "|- Восточноевропейский фолк (lossless)"),
    ("1132", "AudioMP3", "|- Западноевропейский фолк (lossy)"),
    ("1133", "AudioLossless", "|- Западноевропейский фолк (lossless)"),
    (
        "2084",
        "Audio",
        "|- Klezmer и Еврейский фольклор (lossy и lossless)",
    ),
    (
        "1128",
        "AudioMP3",
        "|- Этническая музыка Сибири, Средней и Восточной Азии (lossy)",
    ),
    (
        "1129",
        "AudioLossless",
        "|- Этническая музыка Сибири, Средней и Восточной Азии (lossless)",
    ),
    ("1856", "AudioMP3", "|- Этническая музыка Индии (lossy)"),
    ("2430", "AudioLossless", "|- Этническая музыка Индии (lossless)"),
    (
        "1283",
        "AudioMP3",
        "|- Этническая музыка Африки и Ближнего Востока (lossy)",
    ),
    (
        "2085",
        "AudioLossless",
        "|- Этническая музыка Африки и Ближнего Востока (lossless)",
    ),
    (
        "1282",
        "Audio",
        "|- Фольклорная, Народная, Эстрадная музыка Кавказа и Закавказья (lossy и lossless)",
    ),
    (
        "1284",
        "AudioMP3",
        "|- Этническая музыка Северной и Южной Америки (lossy)",
    ),
    (
        "1285",
        "AudioLossless",
        "|- Этническая музыка Северной и Южной Америки (lossless)",
    ),
    (
        "1138",
        "Audio",
        "|- Этническая музыка Австралии, Тихого и Индийского океанов (lossy и lossless)",
    ),
    ("1136", "AudioMP3", "|- Country, Bluegrass (lossy)"),
    ("1137", "AudioLossless", "|- Country, Bluegrass (lossless)"),
    ("1849", "Audio", "New Age, Relax, Meditative & Flamenco"),
    ("1126", "AudioMP3", "|- New Age & Meditative (lossy)"),
    ("1127", "AudioLossless", "|- New Age & Meditative (lossless)"),
    ("1134", "AudioMP3", "|- Фламенко и акустическая гитара (lossy)"),
    (
        "1135",
        "AudioLossless",
        "|- Фламенко и акустическая гитара (lossless)",
    ),
    ("2018", "Audio", "|- Музыка для бальных танцев (lossy и lossless)"),
    ("855", "Audio", "|- Звуки природы"),
    ("408", "Audio", "Рэп, Хип-Хоп, R'n'B"),
    ("441", "AudioMP3", "|- Отечественный Рэп, Хип-Хоп (lossy)"),
    ("1173", "AudioMP3", "|- Отечественный R'n'B (lossy)"),
    (
        "1486",
        "AudioLossless",
        "|- Отечественный Рэп, Хип-Хоп, R'n'B (lossless)",
    ),
    ("1172", "AudioMP3", "|- Зарубежный R'n'B (lossy)"),
    ("446", "AudioMP3", "|- Зарубежный Рэп, Хип-Хоп (lossy)"),
    ("909", "AudioLossless", "|- Зарубежный Рэп, Хип-Хоп (lossless)"),
    ("1665", "AudioLossless", "|- Зарубежный R'n'B (lossless)"),
    ("1760", "Audio", "Reggae, Ska, Dub"),
    (
        "1764",
        "Audio",
        "|- Rocksteady, Early Reggae, Ska-Jazz, Trad.Ska (lossy и lossless)",
    ),
    ("1767", "AudioMP3", "|- 3rd Wave Ska (lossy)"),
    ("1769", "AudioMP3", "|- Ska-Punk, Ska-Core (lossy)"),
    ("1765", "AudioMP3", "|- Reggae (lossy)"),
    ("1771", "AudioMP3", "|- Dub (lossy)"),
    ("1770", "AudioMP3", "|- Dancehall, Raggamuffin (lossy)"),
    ("1768", "AudioLossless", "|- Reggae, Dancehall, Dub (lossless)"),
    ("1774", "AudioLossless", "|- Ska, Ska-Punk, Ska-Jazz (lossless)"),
    (
        "1772",
        "Audio",
        "|- Отечественный Reggae, Ska, Dub (lossy и lossless)",
    ),
    (
        "2233",
        "Audio",
        "|- Reggae, Ska, Dub (компиляции) (lossy и lossless)",
    ),
    ("416", "Audio", "Саундтреки, караоке и мюзиклы"),
    ("2377", "AudioVideo", "|- Караоке"),
    ("468", "Audio", "|- Минусовки (lossy и lossless)"),
    (
        "691",
        "AudioLossless",
        "|- Саундтреки к отечественным фильмам (lossless)",
    ),
    ("469", "AudioMP3", "|- Саундтреки к отечественным фильмам (lossy)"),
    (
        "786",
        "AudioLossless",
        "|- Саундтреки к зарубежным фильмам (lossless)",
    ),
    ("785", "AudioMP3", "|- Саундтреки к зарубежным фильмам (lossy)"),
    ("1631", "AudioLossless", "|- Саундтреки к сериалам (lossless)"),
    ("1499", "AudioMP3", "|- Саундтреки к сериалам (lossy)"),
    ("715", "Audio", "|- Саундтреки к мультфильмам (lossy и lossless)"),
    ("1388", "AudioLossless", "|- Саундтреки к аниме (lossless)"),
    ("282", "AudioMP3", "|- Саундтреки к аниме (lossy)"),
    (
        "796",
        "AudioMP3",
        "|- Неофициальные саундтреки к фильмам и сериалам (lossy)",
    ),
    ("784", "AudioLossless", "|- Саундтреки к играм (lossless)"),
    ("783", "AudioMP3", "|- Саундтреки к играм (lossy)"),
    ("2331", "AudioMP3", "|- Неофициальные саундтреки к играм (lossy)"),
    ("2431", "Audio", "|- Аранжировки музыки из игр (lossy и lossless)"),
    ("880", "Audio", "|- Мюзикл (lossy и lossless)"),
    ("1215", "Audio", "Шансон, Авторская и Военная песня"),
    ("1220", "AudioLossless", "|- Отечественный шансон (lossless)"),
    ("1221", "AudioMP3", "|- Отечественный шансон (lossy)"),
    ("1334", "AudioMP3", "|- Сборники отечественного шансона (lossy)"),
    ("1216", "AudioLossless", "|- Военная песня, марши (lossless)"),
    ("1223", "AudioMP3", "|- Военная песня, марши (lossy)"),
    ("1224", "AudioLossless", "|- Авторская песня (lossless)"),
    ("1225", "AudioMP3", "|- Авторская песня (lossy)"),
    ("1226", "Audio", "|- Менестрели и ролевики (lossy и lossless)"),
    (
        "782",
        "Audio",
        "Лейбл- и сцен-паки. Неофициальные сборники и ремастеринги. AI-музыка",
    ),
    (
        "577",
        "Audio",
        "|- AI-Music - музыка ИИ, нейросетей (lossy и lossless)",
    ),
    ("1842", "AudioLossless", "|- Лейбл-паки (lossless)"),
    ("1648", "AudioMP3", "|- Лейбл-паки, Сцен-паки (lossy)"),
    (
        "134",
        "AudioLossless",
        "|- Неофициальные сборники и ремастеринги (lossless)",
    ),
    ("965", "AudioMP3", "|- Неофициальные сборники (lossy)"),
    ("2495", "AudioMP3", "Отечественная поп-музыка"),
    (
        "424",
        "AudioMP3",
        "|- Популярная музыка России и стран бывшего СССР (lossy)",
    ),
    (
        "1361",
        "AudioMP3",
        "|- Популярная музыка России и стран бывшего СССР (сборники) (lossy)",
    ),
    (
        "425",
        "AudioLossless",
        "|- Популярная музыка России и стран бывшего СССР (lossless)",
    ),
    ("1635", "AudioMP3", "|- Советская эстрада, ретро, романсы (lossy)"),
    (
        "1634",
        "AudioLossless",
        "|- Советская эстрада, ретро, романсы (lossless)",
    ),
    ("2497", "Audio", "Зарубежная поп-музыка"),
    ("428", "AudioMP3", "|- Зарубежная поп-музыка (lossy)"),
    ("1362", "AudioMP3", "|- Зарубежная поп-музыка (сборники) (lossy)"),
    ("429", "AudioLossless", "|- Зарубежная поп-музыка (lossless)"),
    ("735", "AudioMP3", "|- Итальянская поп-музыка (lossy)"),
    ("1753", "AudioLossless", "|- Итальянская поп-музыка (lossless)"),
    ("2232", "AudioMP3", "|- Латиноамериканская поп-музыка (lossy)"),
    (
        "714",
        "AudioLossless",
        "|- Латиноамериканская поп-музыка (lossless)",
    ),
    ("1331", "AudioMP3", "|- Восточноазиатская поп-музыка (lossy)"),
    (
        "1330",
        "AudioLossless",
        "|- Восточноазиатская поп-музыка (lossless)",
    ),
    ("1219", "AudioMP3", "|- Зарубежный шансон (lossy)"),
    ("1452", "AudioLossless", "|- Зарубежный шансон (lossless)"),
    ("2275", "AudioMP3", "|- Easy Listening, Instrumental Pop (lossy)"),
    (
        "2270",
        "AudioLossless",
        "|- Easy Listening, Instrumental Pop (lossless)",
    ),
    ("1351", "Audio", "|- Сборники песен для детей (lossy и lossless)"),
    ("2499", "Audio", "Eurodance, Disco, Hi-NRG"),
    ("2503", "AudioMP3", "|- Eurodance, Euro-House, Technopop (lossy)"),
    (
        "2504",
        "AudioMP3",
        "|- Eurodance, Euro-House, Technopop (сборники) (lossy)",
    ),
    (
        "2502",
        "AudioLossless",
        "|- Eurodance, Euro-House, Technopop (lossless)",
    ),
    (
        "2501",
        "AudioMP3",
        "|- Disco, Italo-Disco, Euro-Disco, Hi-NRG (lossy)",
    ),
    (
        "2505",
        "AudioMP3",
        "|- Disco, Italo-Disco, Euro-Disco, Hi-NRG (сборники) (lossy)",
    ),
    (
        "2500",
        "AudioLossless",
        "|- Disco, Italo-Disco, Euro-Disco, Hi-NRG (lossless)",
    ),
    ("2267", "Audio", "Зарубежный джаз"),
    ("2277", "AudioLossless", "|- Early Jazz, Swing, Gypsy (lossless)"),
    ("2278", "AudioLossless", "|- Bop (lossless)"),
    ("2279", "AudioLossless", "|- Mainstream Jazz, Cool (lossless)"),
    ("2280", "AudioLossless", "|- Jazz Fusion (lossless)"),
    ("2281", "AudioLossless", "|- World Fusion, Ethnic Jazz (lossless)"),
    (
        "2282",
        "AudioLossless",
        "|- Avant-Garde Jazz, Free Improvisation (lossless)",
    ),
    (
        "2353",
        "AudioLossless",
        "|- Modern Creative, Third Stream (lossless)",
    ),
    ("2284", "AudioLossless", "|- Smooth, Jazz-Pop (lossless)"),
    ("2285", "AudioLossless", "|- Vocal Jazz (lossless)"),
    ("2283", "AudioLossless", "|- Funk, Soul, R&B (lossless)"),
    (
        "2286",
        "AudioLossless",
        "|- Сборники зарубежного джаза (lossless)",
    ),
    ("2287", "AudioMP3", "|- Зарубежный джаз (lossy)"),
    ("2268", "Audio", "Зарубежный блюз"),
    (
        "2293",
        "AudioLossless",
        "|- Blues (Texas, Chicago, Modern and Others) (lossless)",
    ),
    ("2292", "AudioLossless", "|- Blues-rock (lossless)"),
    (
        "2290",
        "AudioLossless",
        "|- Roots, Pre-War Blues, Early R&B, Gospel (lossless)",
    ),
    (
        "2289",
        "AudioLossless",
        "|- Зарубежный блюз (сборники; Tribute VA) (lossless)",
    ),
    ("2288", "AudioMP3", "|- Зарубежный блюз (lossy)"),
    ("2269", "Audio", "Отечественный джаз и блюз"),
    ("2297", "AudioLossless", "|- Отечественный джаз (lossless)"),
    ("2295", "AudioMP3", "|- Отечественный джаз (lossy)"),
    ("2296", "AudioLossless", "|- Отечественный блюз (lossless)"),
    ("2298", "AudioMP3", "|- Отечественный блюз (lossy)"),
    ("1698", "Audio", "Зарубежный Rock"),
    ("1702", "AudioLossless", "|- Classic Rock & Hard Rock (lossless)"),
    ("1703", "AudioMP3", "|- Classic Rock & Hard Rock (lossy)"),
    ("1704", "AudioLossless", "|- Progressive & Art-Rock (lossless)"),
    ("1705", "AudioMP3", "|- Progressive & Art-Rock (lossy)"),
    ("1706", "AudioLossless", "|- Folk-Rock (lossless)"),
    ("1707", "AudioMP3", "|- Folk-Rock (lossy)"),
    (
        "2329",
        "AudioLossless",
        "|- AOR (Melodic Hard Rock, Arena rock) (lossless)",
    ),
    (
        "2330",
        "AudioMP3",
        "|- AOR (Melodic Hard Rock, Arena rock) (lossy)",
    ),
    ("1708", "AudioLossless", "|- Pop-Rock & Soft Rock (lossless)"),
    ("1709", "AudioMP3", "|- Pop-Rock & Soft Rock (lossy)"),
    ("1710", "AudioLossless", "|- Instrumental Guitar Rock (lossless)"),
    ("1711", "AudioMP3", "|- Instrumental Guitar Rock (lossy)"),
    (
        "1712",
        "AudioLossless",
        "|- Rockabilly, Psychobilly, Rock'n'Roll (lossless)",
    ),
    (
        "1713",
        "AudioMP3",
        "|- Rockabilly, Psychobilly, Rock'n'Roll (lossy)",
    ),
    ("731", "AudioLossless", "|- Сборники зарубежного рока (lossless)"),
    ("1799", "AudioMP3", "|- Сборники зарубежного рока (lossy)"),
    ("1714", "AudioLossless", "|- Восточноазиатский рок (lossless)"),
    ("1715", "AudioMP3", "|- Восточноазиатский рок (lossy)"),
    ("1716", "Audio", "Зарубежный Metal"),
    (
        "1796",
        "AudioLossless",
        "|- Avant-garde, Experimental Metal (lossless)",
    ),
    ("1797", "AudioMP3", "|- Avant-garde, Experimental Metal (lossy)"),
    ("1719", "AudioLossless", "|- Black (lossless)"),
    ("1778", "AudioMP3", "|- Black (lossy)"),
    ("1779", "AudioLossless", "|- Death, Doom (lossless)"),
    ("1780", "AudioMP3", "|- Death, Doom (lossy)"),
    ("1720", "AudioLossless", "|- Folk, Pagan, Viking (lossless)"),
    ("798", "AudioMP3", "|- Folk, Pagan, Viking (lossy)"),
    ("1724", "AudioLossless", "|- Gothic Metal (lossless)"),
    ("1725", "AudioMP3", "|- Gothic Metal (lossy)"),
    ("1730", "AudioLossless", "|- Grind, Brutal Death (lossless)"),
    ("1731", "AudioMP3", "|- Grind, Brutal Death (lossy)"),
    ("1726", "AudioLossless", "|- Heavy, Power, Progressive (lossless)"),
    ("1727", "AudioMP3", "|- Heavy, Power, Progressive (lossy)"),
    (
        "1815",
        "AudioLossless",
        "|- Sludge, Stoner, Post-Metal (lossless)",
    ),
    ("1816", "AudioMP3", "|- Sludge, Stoner, Post-Metal (lossy)"),
    ("1728", "AudioLossless", "|- Thrash, Speed (lossless)"),
    ("1729", "AudioMP3", "|- Thrash, Speed (lossy)"),
    ("2230", "AudioLossless", "|- Сборники (lossless)"),
    ("2231", "AudioMP3", "|- Сборники (lossy)"),
    ("1732", "Audio", "Зарубежные Alternative, Punk, Independent"),
    ("1736", "AudioLossless", "|- Alternative & Nu-metal (lossless)"),
    ("1737", "AudioMP3", "|- Alternative & Nu-metal (lossy)"),
    ("1738", "AudioLossless", "|- Punk (lossless)"),
    ("1739", "AudioMP3", "|- Punk (lossy)"),
    ("1740", "AudioLossless", "|- Hardcore (lossless)"),
    ("1741", "AudioMP3", "|- Hardcore (lossy)"),
    (
        "1773",
        "AudioLossless",
        "|- Indie Rock, Indie Pop, Dream Pop, Brit-Pop (lossless)",
    ),
    (
        "202",
        "AudioMP3",
        "|- Indie Rock, Indie Pop, Dream Pop, Brit-Pop (lossy)",
    ),
    (
        "172",
        "AudioLossless",
        "|- Post-Punk, Shoegaze, Garage Rock, Noise Rock (lossless)",
    ),
    (
        "236",
        "AudioMP3",
        "|- Post-Punk, Shoegaze, Garage Rock, Noise Rock (lossy)",
    ),
    ("1742", "AudioLossless", "|- Post-Rock (lossless)"),
    ("1743", "AudioMP3", "|- Post-Rock (lossy)"),
    (
        "1744",
        "AudioLossless",
        "|- Industrial & Post-industrial (lossless)",
    ),
    ("1745", "AudioMP3", "|- Industrial & Post-industrial (lossy)"),
    (
        "1746",
        "AudioLossless",
        "|- Emocore, Post-hardcore, Metalcore (lossless)",
    ),
    ("1747", "AudioMP3", "|- Emocore, Post-hardcore, Metalcore (lossy)"),
    ("1748", "AudioLossless", "|- Gothic Rock & Dark Folk (lossless)"),
    ("1749", "AudioMP3", "|- Gothic Rock & Dark Folk (lossy)"),
    (
        "2175",
        "AudioLossless",
        "|- Avant-garde, Experimental Rock (lossless)",
    ),
    ("2174", "AudioMP3", "|- Avant-garde, Experimental Rock (lossy)"),
    ("722", "Audio", "Отечественный Rock, Metal"),
    ("737", "AudioLossless", "|- Rock (lossless)"),
    ("738", "AudioMP3", "|- Rock (lossy)"),
    (
        "464",
        "AudioLossless",
        "|- Alternative, Punk, Independent (lossless)",
    ),
    ("463", "AudioMP3", "|- Alternative, Punk, Independent (lossy)"),
    ("739", "AudioLossless", "|- Metal (lossless)"),
    ("740", "AudioMP3", "|- Metal (lossy)"),
    (
        "951",
        "AudioLossless",
        "|- Rock на языках народов xUSSR (lossless)",
    ),
    ("952", "AudioMP3", "|- Rock на языках народов xUSSR (lossy)"),
    (
        "1821",
        "Audio",
        "Trance, Goa Trance, Psy-Trance, PsyChill, Ambient, Dub",
    ),
    ("1844", "AudioLossless", "|- Goa Trance, Psy-Trance (lossless)"),
    ("1822", "AudioMP3", "|- Goa Trance, Psy-Trance (lossy)"),
    ("1894", "AudioLossless", "|- PsyChill, Ambient, Dub (lossless)"),
    ("1895", "AudioMP3", "|- PsyChill, Ambient, Dub (lossy)"),
    (
        "460",
        "AudioMP3",
        "|- Goa Trance, Psy-Trance, PsyChill, Ambient, Dub (Live Sets, Mixes) (lossy)",
    ),
    ("1818", "AudioLossless", "|- Trance (lossless)"),
    ("1819", "AudioMP3", "|- Trance (lossy)"),
    ("1847", "AudioMP3", "|- Trance (Singles, EPs) (lossy)"),
    (
        "1824",
        "AudioMP3",
        "|- Trance (Radioshows, Podcasts, Live Sets, Mixes) (lossy)",
    ),
    ("1807", "Audio", "House, Techno, Hardcore, Hardstyle, Jumpstyle"),
    (
        "1829",
        "AudioLossless",
        "|- Hardcore, Hardstyle, Jumpstyle (lossless)",
    ),
    ("1830", "AudioMP3", "|- Hardcore, Hardstyle, Jumpstyle (lossy)"),
    (
        "1831",
        "AudioMP3",
        "|- Hardcore, Hardstyle, Jumpstyle (vinyl, web)",
    ),
    ("1857", "AudioLossless", "|- House (lossless)"),
    (
        "1859",
        "AudioMP3",
        "|- House (Radioshow, Podcast, Liveset, Mixes)",
    ),
    ("1858", "AudioMP3", "|- House (lossy)"),
    ("840", "AudioMP3", "|- House (Проморелизы, сборники) (lossy)"),
    ("1860", "AudioMP3", "|- House (Singles, EPs) (lossy)"),
    ("1825", "AudioLossless", "|- Techno (lossless)"),
    ("1826", "AudioMP3", "|- Techno (lossy)"),
    (
        "1827",
        "AudioMP3",
        "|- Techno (Radioshows, Podcasts, Livesets, Mixes)",
    ),
    ("1828", "AudioMP3", "|- Techno (Singles, EPs) (lossy)"),
    (
        "1808",
        "Audio",
        "Drum & Bass, Jungle, Breakbeat, Dubstep, IDM, Electro",
    ),
    (
        "797",
        "AudioLossless",
        "|- Electro, Electro-Freestyle, Nu Electro (lossless)",
    ),
    (
        "1805",
        "AudioMP3",
        "|- Electro, Electro-Freestyle, Nu Electro (lossy)",
    ),
    ("1832", "AudioLossless", "|- Drum & Bass, Jungle (lossless)"),
    ("1833", "AudioMP3", "|- Drum & Bass, Jungle (lossy)"),
    (
        "1834",
        "AudioMP3",
        "|- Drum & Bass, Jungle (Radioshows, Podcasts, Livesets, Mixes)",
    ),
    ("1836", "AudioLossless", "|- Breakbeat (lossless)"),
    ("1837", "AudioMP3", "|- Breakbeat (lossy)"),
    ("1839", "AudioLossless", "|- Dubstep (lossless)"),
    ("454", "AudioMP3", "|- Dubstep (lossy)"),
    (
        "1838",
        "AudioMP3",
        "|- Breakbeat, Dubstep (Radioshows, Podcasts, Livesets, Mixes)",
    ),
    ("1840", "AudioLossless", "|- IDM (lossless)"),
    ("1841", "AudioMP3", "|- IDM (lossy)"),
    ("2229", "AudioMP3", "|- IDM Discography & Collections (lossy)"),
    ("1809", "Audio", "Chillout, Lounge, Downtempo, Trip-Hop"),
    (
        "1861",
        "AudioLossless",
        "|- Chillout, Lounge, Downtempo (lossless)",
    ),
    ("1862", "AudioMP3", "|- Chillout, Lounge, Downtempo (lossy)"),
    (
        "1947",
        "AudioLossless",
        "|- Nu Jazz, Acid Jazz, Future Jazz (lossless)",
    ),
    ("1946", "AudioMP3", "|- Nu Jazz, Acid Jazz, Future Jazz (lossy)"),
    (
        "1945",
        "AudioLossless",
        "|- Trip Hop, Abstract Hip-Hop (lossless)",
    ),
    ("1944", "AudioMP3", "|- Trip Hop, Abstract Hip-Hop (lossy)"),
    (
        "1810",
        "Audio",
        "Traditional Electronic, Ambient, Modern Classical, Electroacoustic, Experimental",
    ),
    (
        "1864",
        "AudioLossless",
        "|- Traditional Electronic, Ambient (lossless)",
    ),
    ("1865", "AudioMP3", "|- Traditional Electronic, Ambient (lossy)"),
    (
        "1871",
        "AudioLossless",
        "|- Modern Classical, Electroacoustic (lossless)",
    ),
    ("1867", "AudioMP3", "|- Modern Classical, Electroacoustic (lossy)"),
    ("1869", "AudioLossless", "|- Experimental (lossless)"),
    ("1873", "AudioMP3", "|- Experimental (lossy)"),
    (
        "1811",
        "Audio",
        "Industrial, Noise, EBM, Dark Electro, Aggrotech, Cyberpunk, Synthpop, New Wave",
    ),
    (
        "1868",
        "AudioLossless",
        "|- EBM, Dark Electro, Aggrotech (lossless)",
    ),
    ("1875", "AudioMP3", "|- EBM, Dark Electro, Aggrotech (lossy)"),
    ("1877", "AudioLossless", "|- Industrial, Noise (lossless)"),
    ("1878", "AudioMP3", "|- Industrial, Noise (lossy)"),
    (
        "1907",
        "Audio",
        "|- Cyberpunk, 8-bit, Chiptune (lossy & lossless)",
    ),
    (
        "1880",
        "AudioLossless",
        "|- Synthpop, Futurepop, New Wave, Electropop (lossless)",
    ),
    (
        "1881",
        "AudioMP3",
        "|- Synthpop, Futurepop, New Wave, Electropop (lossy)",
    ),
    (
        "466",
        "AudioLossless",
        "|- Synthwave, Spacesynth, Dreamwave, Retrowave, Outrun (lossless)",
    ),
    (
        "465",
        "AudioMP3",
        "|- Synthwave, Spacesynth, Dreamwave, Retrowave, Outrun (lossy)",
    ),
    (
        "1866",
        "AudioLossless",
        "|- Darkwave, Neoclassical, Ethereal, Dungeon Synth (lossless)",
    ),
    (
        "406",
        "AudioMP3",
        "|- Darkwave, Neoclassical, Ethereal, Dungeon Synth (lossy)",
    ),
    ("1299", "Audio", "Hi-Res stereo и многоканальная музыка"),
    ("1163", "Audio", "|- Многоканальная музыка в формате Dolby Atmos"),
    (
        "1164",
        "Audio",
        "|- Классическая вокальная и хоровая музыка, Classical Crossover (Hi-R..",
    ),
    (
        "1884",
        "Audio",
        "|- Классическая инструментальная музыка, Classical Crossover (Hi-Res)",
    ),
    ("1885", "Audio", "|- Поп-музыка (Hi-Res)"),
    (
        "2513",
        "Audio",
        "|- New Age, Relax, Meditative & Flamenco (Hi-Res stereo и многоканальная музыка)",
    ),
    ("1755", "Audio", "|- Rock (Hi-Res)"),
    ("1757", "Audio", "|- Prog Rock & Art Rock (Hi-Res)"),
    ("1890", "Audio", "|- Metal (Hi-Res)"),
    ("1396", "Audio", "|- Alternative, Punk, Independent (Hi-Res)"),
    (
        "2302",
        "Audio",
        "|- Jazz, Bop, Cool, Fusion, Avant-Garde Jazz (Hi-Res)",
    ),
    ("2346", "Audio", "|- Bop (Hi-Res)"),
    (
        "2303",
        "Audio",
        "|- Vocal Jazz, Funk, Soul, R&B, Jazz-Pop (Hi-Res)",
    ),
    ("2345", "Audio", "|- Blues (Hi-Res)"),
    ("1893", "Audio", "|- Электронная музыка (Hi-Res)"),
    ("1397", "Audio", "|- Саундтреки (Hi-Res)"),
    ("2512", "Audio", "|- Музыка других жанров (Hi-Res)"),
    ("2219", "Audio", "Оцифровки с аналоговых носителей"),
    (
        "1660",
        "Audio",
        "|- Классика и классика в современной обработке (оцифровки)",
    ),
    (
        "506",
        "Audio",
        "|- Фольклор, народная и этническая музыка (оцифровки)",
    ),
    (
        "1835",
        "Audio",
        "|- Rap, Hip-Hop, R'n'B, Reggae, Ska, Dub (оцифровки)",
    ),
    ("1625", "Audio", "|- Саундтреки и мюзиклы (оцифровки)"),
    (
        "1217",
        "Audio",
        "|- Шансон, авторские, военные песни и марши (оцифровки)",
    ),
    ("974", "Audio", "|- Музыка других жанров (оцифровки)"),
    ("1444", "Audio", "|- Зарубежная поп-музыка (оцифровки)"),
    (
        "2401",
        "Audio",
        "|- Советская эстрада, ретро, романсы (оцифровки)",
    ),
    ("239", "Audio", "|- Отечественная поп-музыка (оцифровки)"),
    ("450", "Audio", "|- Инструментальная поп-музыка (оцифровки)"),
    ("2301", "Audio", "|- Джаз и блюз (оцифровки)"),
    ("123", "Audio", "|- Alternative, Punk, Independent (оцифровки)"),
    ("1756", "Audio", "|- Зарубежная рок-музыка (оцифровки)"),
    ("1758", "Audio", "|- Отечественная рок-музыка (оцифровки)"),
    ("1766", "Audio", "|- Зарубежный и Отечественный Metal (оцифровки)"),
    ("1754", "Audio", "|- Электронная музыка (оцифровки)"),
    ("860", "Audio", "Неофициальные конверсии цифровых форматов"),
    ("453", "Audio", "|- Конверсии Quadraphonic"),
    ("1170", "Audio", "|- Конверсии SACD"),
    ("1759", "Audio", "|- Конверсии Blu-Ray, ADVD и DVD-Audio"),
    ("1852", "Audio", "|- Апмиксы-Upmixes"),
    ("413", "AudioVideo", "Музыкальное SD видео"),
    (
        "445",
        "AudioVideo",
        "|- Классическая и современная академическая музыка (Видео)",
    ),
    ("702", "AudioVideo", "|- Опера, Оперетта и Мюзикл (Видео)"),
    ("1990", "AudioVideo", "|- Балет и современная хореография (Видео)"),
    (
        "1793",
        "AudioVideo",
        "|- Классика в современной обработке, Classical Crossover (Видео)",
    ),
    (
        "1141",
        "AudioVideo",
        "|- Фольклор, Народная и Этническая музыка и фламенко (Видео)",
    ),
    (
        "1775",
        "AudioVideo",
        "|- New Age, Relax, Meditative, Рэп, Хип-Хоп, R'n'B, Reggae, Ska, Dub (Видео)",
    ),
    (
        "1227",
        "AudioVideo",
        "|- Зарубежный и Отечественный Шансон, Авторская и Военная песня (Видео)",
    ),
    (
        "475",
        "AudioVideo",
        "|- Музыка других жанров, Советская эстрада, ретро, романсы (Видео)",
    ),
    ("1121", "AudioVideo", "|- Отечественная поп-музыка (Видео)"),
    (
        "431",
        "AudioVideo",
        "|- Зарубежная Поп-музыка, Eurodance, Disco (Видео)",
    ),
    ("2378", "AudioVideo", "|- Восточноазиатская поп-музыка (Видео)"),
    ("1039", "AudioVideo", "|- Восточноазиатский Rock (Видео)"),
    (
        "2383",
        "AudioVideo",
        "|- Разножанровые сборные концерты и сборники видеоклипов (Видео)",
    ),
    ("2305", "AudioVideo", "|- Джаз и Блюз (Видео)"),
    ("1782", "AudioVideo", "|- Rock (Видео)"),
    ("1787", "AudioVideo", "|- Metal (Видео)"),
    (
        "1789",
        "AudioVideo",
        "|- Зарубежный Alternative, Punk, Independent (Видео)",
    ),
    (
        "1791",
        "AudioVideo",
        "|- Отечественный Рок, Панк, Альтернатива (Видео)",
    ),
    ("1912", "AudioVideo", "|- Электронная музыка (Видео)"),
    (
        "1189",
        "AudioVideo",
        "|- Документальные фильмы о музыке и музыкантах (Видео)",
    ),
    ("2403", "AudioVideo", "Музыкальное DVD видео"),
    (
        "984",
        "AudioVideo",
        "|- Классическая и современная академическая музыка (DVD Видео)",
    ),
    ("983", "AudioVideo", "|- Опера, Оперетта и Мюзикл (DVD Видео)"),
    (
        "2352",
        "AudioVideo",
        "|- Балет и современная хореография (DVD Видео)",
    ),
    (
        "2384",
        "AudioVideo",
        "|- Классика в современной обработке, Classical Crossover (DVD Видео)",
    ),
    (
        "1142",
        "AudioVideo",
        "|- Фольклор, Народная и Этническая музыка и Flamenco (DVD Видео)",
    ),
    (
        "1107",
        "AudioVideo",
        "|- New Age, Relax, Meditative, Рэп, Хип-Хоп, R'n'B, Reggae, Ska, Dub (DVD Видео)",
    ),
    (
        "1228",
        "AudioVideo",
        "|- Зарубежный и Отечественный Шансон, Авторская и Военная песня (DVD Видео)",
    ),
    (
        "988",
        "AudioVideo",
        "|- Музыка других жанров, Советская эстрада, ретро, романсы (DVD Видео)",
    ),
    ("1122", "AudioVideo", "|- Отечественная поп-музыка (DVD Видео)"),
    (
        "986",
        "AudioVideo",
        "|- Зарубежная Поп-музыка, Eurodance, Disco (DVD Видео)",
    ),
    (
        "2379",
        "AudioVideo",
        "|- Восточноазиатская поп-музыка (DVD Видео)",
    ),
    ("1038", "AudioVideo", "|- Восточноазиатский Rock (DVD Видео)"),
    (
        "2088",
        "AudioVideo",
        "|- Разножанровые сборные концерты и сборники видеоклипов (DVD Видео)",
    ),
    ("2304", "AudioVideo", "|- Джаз и Блюз (DVD Видео)"),
    ("1783", "AudioVideo", "|- Зарубежный Rock (DVD Видео)"),
    ("1788", "AudioVideo", "|- Зарубежный Metal (DVD Видео)"),
    (
        "1790",
        "AudioVideo",
        "|- Зарубежный Alternative, Punk, Independent (DVD Видео)",
    ),
    (
        "1792",
        "AudioVideo",
        "|- Отечественный Рок, Метал, Панк, Альтернатива (DVD Видео)",
    ),
    ("1886", "AudioVideo", "|- Электронная музыка (DVD Видео)"),
    (
        "2509",
        "AudioVideo",
        "|- Документальные фильмы о музыке и музыкантах (DVD Видео)",
    ),
    ("2507", "AudioVideo", "Неофициальные DVD видео"),
    (
        "2263",
        "AudioVideo",
        "|- Классическая музыка, Опера, Балет, Мюзикл (Неофициальные DVD Видео)",
    ),
    (
        "2511",
        "AudioVideo",
        "|- Шансон, Авторская песня, Сборные концерты, МДЖ (Неофициальные DVD Видео)",
    ),
    (
        "2264",
        "AudioVideo",
        "|- Зарубежная и Отечественная Поп-музыка (Неофициальные DVD Видео)",
    ),
    ("2262", "AudioVideo", "|- Джаз и Блюз (Неофициальные DVD Видео)"),
    (
        "2261",
        "AudioVideo",
        "|- Зарубежная и Отечественная Рок-музыка (Неофициальные DVD Видео)",
    ),
    (
        "1887",
        "AudioVideo",
        "|- Электронная музыка (Неофициальные DVD Видео)",
    ),
    ("2531", "AudioVideo", "|- Прочие жанры (Неофициальные DVD Видео)"),
    ("2400", "AudioVideo", "Музыкальное HD видео"),
    (
        "1812",
        "AudioVideo",
        "|- Классическая и современная академическая музыка (HD Видео)",
    ),
    ("655", "AudioVideo", "|- Опера, Оперетта и Мюзикл (HD Видео)"),
    (
        "1777",
        "AudioVideo",
        "|- Балет и современная хореография (HD Видео)",
    ),
    (
        "2530",
        "AudioVideo",
        "|- Фольклор, Народная, Этническая музыка и Flamenco (HD Видео)",
    ),
    (
        "2529",
        "AudioVideo",
        "|- New Age, Relax, Meditative, Рэп, Хип-Хоп, R'n'B, Reggae, Ska, Dub (HD Видео)",
    ),
    (
        "1781",
        "AudioVideo",
        "|- Музыка других жанров, Разножанровые сборные концерты (HD видео)",
    ),
    ("2508", "AudioVideo", "|- Зарубежная поп-музыка (HD Видео)"),
    ("2426", "AudioVideo", "|- Отечественная поп-музыка (HD Видео)"),
    ("2351", "AudioVideo", "|- Восточноазиатская Поп-музыка (HD Видео)"),
    ("1340", "AudioVideo", "|- Восточноазиатский Rock (HD Видео)"),
    ("2306", "AudioVideo", "|- Джаз и Блюз (HD Видео)"),
    ("1795", "AudioVideo", "|- Зарубежный рок (HD Видео)"),
    ("2271", "AudioVideo", "|- Отечественный рок (HD видео)"),
    ("1913", "AudioVideo", "|- Электронная музыка (HD Видео)"),
    ("1784", "AudioVideo", "|- UHD музыкальное видео"),
    (
        "1892",
        "AudioVideo",
        "|- Документальные фильмы о музыке и музыкантах (HD Видео)",
    ),
    (
        "2266",
        "AudioVideo",
        "|- Официальные апскейлы (Blu-ray, HDTV, WEB-DL)",
    ),
    (
        "518",
        "AudioVideo",
        "Некондиционное музыкальное видео (Видео, DVD видео, HD видео)",
    ),
    ("5", "PCGames", "Игры для Windows"),
    ("635", "PCGames", "|- Горячие Новинки"),
    ("127", "PCGames", "|- Аркады"),
    ("2203", "PCGames", "|- Файтинги"),
    ("647", "PCGames", "|- Экшены от первого лица"),
    ("646", "PCGames", "|- Экшены от третьего лица"),
    ("50", "PCGames", "|- Хорроры"),
    ("53", "PCGames", "|- Приключения и квесты"),
    ("1008", "PCGames", "|- Квесты в стиле \"Поиск предметов\""),
    ("900", "PCGames", "|- Визуальные новеллы"),
    ("128", "PCGames", "|- Для самых маленьких"),
    ("2204", "PCGames", "|- Логические игры"),
    ("278", "PCGames", "|- Шахматы"),
    ("52", "PCGames", "|- Ролевые игры"),
    ("54", "PCGames", "|- Симуляторы"),
    ("51", "PCGames", "|- Стратегии в реальном времени"),
    ("2226", "PCGames", "|- Пошаговые стратегии"),
    ("2118", "PCGames", "|- Антологии и сборники игр"),
    ("1310", "PCGames", "|- Старые игры (Экшены)"),
    ("2410", "PCGames", "|- Старые игры (Ролевые игры)"),
    ("2205", "PCGames", "|- Старые игры (Стратегии)"),
    ("2225", "PCGames", "|- Старые игры (Приключения и квесты)"),
    ("2206", "PCGames", "|- Старые игры (Симуляторы)"),
    ("1007", "PCGames", "|- Старые игры (Аркады)"),
    ("2228", "PCGames", "|- IBM-PC-несовместимые компьютеры"),
    ("139", "PCGames", "Прочее для Windows-игр"),
    (
        "2478",
        "PCGames",
        "|- Официальные патчи, моды, плагины, дополнения",
    ),
    (
        "2480",
        "PCGames",
        "|- Неофициальные модификации, плагины, дополнения",
    ),
    ("2481", "PCGames", "|- Русификаторы"),
    (
        "2142",
        "PCGames",
        "Прочее для Microsoft Flight Simulator, Prepar3D, X-Plane",
    ),
    (
        "2060",
        "PCGames",
        "|- Сценарии, меши и аэропорты для FS2004, FSX, P3D",
    ),
    ("2145", "PCGames", "|- Самолёты и вертолёты для FS2004, FSX, P3D"),
    (
        "2146",
        "PCGames",
        "|- Миссии, трафик, звуки, паки и утилиты для FS2004, FSX, P3D",
    ),
    (
        "2143",
        "PCGames",
        "|- Сценарии, миссии, трафик, звуки, паки и утилиты для X-Plane",
    ),
    ("2012", "PCGames", "|- Самолёты и вертолёты для X-Plane"),
    ("960", "PCMac", "Игры для Apple Macintosh"),
    ("537", "PCMac", "|- Нативные игры для Mac"),
    (
        "637",
        "PCMac",
        "|- Игры для Mac с Wineskin, DOSBox, Cider и другими",
    ),
    ("899", "PCGames", "Игры для Linux"),
    ("1992", "PCGames", "|- Нативные игры для Linux"),
    ("2059", "PCGames", "|- Игры для Linux с Wine, DOSBox и другими"),
    ("548", "Console", "Игры для консолей"),
    ("908", "Console", "|- PS"),
    ("357", "ConsoleOther", "|- PS2"),
    ("886", "ConsolePS3", "|- PS3"),
    ("973", "ConsolePS4", "|- PS4"),
    ("546", "ConsoleOther", "|- PS5"),
    ("1352", "ConsolePSP", "|- PSP"),
    ("1116", "ConsolePSP", "|- Игры PS1 для PSP"),
    ("595", "ConsolePSVita", "|- PS Vita"),
    ("887", "ConsoleXBox", "|- Original Xbox"),
    ("510", "ConsoleXBox360", "|- Xbox 360"),
    ("773", "ConsoleWii", "|- Wii U/Wii/GameCube"),
    ("774", "ConsoleNDS", "|- 3DS/DS"),
    ("1605", "Console", "|- Switch"),
    ("968", "Console", "|- Dreamcast"),
    ("129", "Console", "|- Остальные платформы"),
    ("2185", "ConsoleOther", "Видео для консолей"),
    ("2487", "ConsoleOther", "|- Видео для PS Vita"),
    ("2182", "ConsoleOther", "|- Фильмы для PSP"),
    ("2181", "ConsoleOther", "|- Сериалы для PSP"),
    ("2180", "ConsoleOther", "|- Мультфильмы для PSP"),
    ("2179", "ConsoleOther", "|- Дорамы для PSP"),
    ("2186", "ConsoleOther", "|- Аниме для PSP"),
    ("700", "ConsoleOther", "|- Видео для PSP"),
    ("1926", "ConsoleOther", "|- Видео для PS3 и других консолей"),
    ("650", "PCMobileOther", "Игры для мобильных устройств"),
    ("2149", "PCMobileAndroid", "|- Игры для Android"),
    ("2420", "ConsoleOther", "|- Игры для Oculus Quest"),
    ("1004", "PCMobileOther", "|- Игры для Symbian"),
    ("1002", "PCMobileOther", "|- Игры для Windows Mobile"),
    ("240", "OtherMisc", "Игровое видео"),
    ("2415", "OtherMisc", "|- Видеопрохождения игр"),
    ("1012", "PC", "Операционные системы от Microsoft"),
    ("2489", "PC", "|- Оригинальные образы Windows"),
    ("2523", "PC", "|- Сборки Windows 8 и далее"),
    ("2153", "PC", "|- Сборки Windows XP - Windows 7"),
    ("1019", "PC", "|- Операционные системы выпущенные до Windows XP"),
    ("1021", "PC", "|- Серверные ОС (оригинальные + сборки)"),
    (
        "1025",
        "PC",
        "|- Разное (сборки All-in-One, пакеты обновлений, утилиты, и прочее)",
    ),
    ("1376", "PC", "Linux, Unix и другие ОС"),
    ("1379", "PC", "|- Операционные системы (Linux, Unix)"),
    ("1381", "PC", "|- Программное обеспечение (Linux, Unix)"),
    ("1473", "PC", "|- Другие ОС и ПО под них"),
    ("1013", "PC", "Системные программы"),
    ("1028", "PC", "|- Работа с жёстким диском"),
    ("1029", "PC", "|- Резервное копирование"),
    ("1030", "PC", "|- Архиваторы и файловые менеджеры"),
    ("1031", "PC", "|- Программы для настройки и оптимизации ОС"),
    ("1032", "PC", "|- Сервисное обслуживание компьютера"),
    ("1033", "PC", "|- Работа с носителями информации"),
    ("1034", "PC", "|- Информация и диагностика"),
    ("1066", "PC", "|- Программы для интернет и сетей"),
    (
        "1035",
        "PC",
        "|- ПО для защиты компьютера (Антивирусное ПО, Фаерволлы)",
    ),
    ("1536", "PC", "|- Драйверы и прошивки"),
    (
        "1051",
        "PC",
        "|- Оригинальные диски к компьютерам и комплектующим",
    ),
    ("1040", "PC", "|- Серверное ПО для Windows"),
    ("1041", "PC", "|- Изменение интерфейса ОС Windows"),
    ("1636", "PC", "|- Скринсейверы"),
    ("1042", "PC", "|- Разное (Системные программы под Windows)"),
    (
        "1014",
        "PC",
        "Системы для бизнеса, офиса, научной и проектной работы",
    ),
    ("2134", "PC", "|- Медицина - интерактивный софт"),
    ("1060", "PC", "|- Всё для дома: кройка, шитьё, кулинария"),
    ("1061", "PC", "|- Офисные системы"),
    ("1062", "PC", "|- Системы для бизнеса"),
    ("1067", "PC", "|- Распознавание текста, звука и синтез речи"),
    ("1086", "PC", "|- Работа с PDF и DjVu"),
    ("1068", "PC", "|- Словари, переводчики"),
    ("1063", "PC", "|- Системы для научной работы"),
    ("1087", "PC", "|- САПР (общие и машиностроительные)"),
    ("1192", "PC", "|- САПР (электроника, автоматика, ГАП)"),
    ("1088", "PC", "|- Программы для архитекторов и строителей"),
    (
        "1193",
        "PC",
        "|- Библиотеки и проекты для архитекторов и дизайнеров интерьеров",
    ),
    ("1071", "PC", "|- Прочие справочные системы"),
    (
        "1073",
        "PC",
        "|- Разное (Системы для бизнеса, офиса, научной и проектной работы)",
    ),
    ("1052", "PC", "Веб-разработка и Программирование"),
    ("1053", "PC", "|- WYSIWYG Редакторы для веб-диза"),
    ("1054", "PC", "|- Текстовые редакторы с подсветкой"),
    (
        "1055",
        "PC",
        "|- Среды программирования, компиляторы и вспомогательные программы",
    ),
    ("1056", "PC", "|- Компоненты для сред программирования"),
    ("2077", "PC", "|- Системы управления базами данных"),
    (
        "1057",
        "PC",
        "|- Скрипты и движки сайтов, CMS а также расширения к ним",
    ),
    ("1018", "PC", "|- Шаблоны для сайтов и CMS"),
    ("1058", "PC", "|- Разное (Веб-разработка и программирование)"),
    ("1016", "PC", "Программы для работы с мультимедиа и 3D"),
    (
        "1195",
        "PC",
        "|- Тестовые диски для настройки аудио/видео аппаратуры",
    ),
    ("1079", "PC", "|- Программные комплекты"),
    ("1080", "PC", "|- Плагины для программ компании Adobe"),
    ("1081", "PC", "|- Графические редакторы"),
    (
        "1082",
        "PC",
        "|- Программы для верстки, печати и работы со шрифтами",
    ),
    ("1083", "PC", "|- 3D моделирование, рендеринг и плагины для них"),
    ("1084", "PC", "|- Анимация"),
    ("1085", "PC", "|- Создание BD/HD/DVD-видео"),
    ("1089", "PC", "|- Редакторы видео"),
    ("1090", "PC", "|- Видео- Аудио- конверторы"),
    (
        "1065",
        "PC",
        "|- Аудио- и видео-, CD- проигрыватели и каталогизаторы",
    ),
    ("1064", "PC", "|- Каталогизаторы и просмотрщики графики"),
    (
        "1092",
        "PC",
        "|- Разное (Программы для работы с мультимедиа и 3D)",
    ),
    ("1204", "PC", "|- Виртуальные студии, секвенсоры и аудиоредакторы"),
    ("1027", "PC", "|- Виртуальные инструменты и синтезаторы"),
    ("1199", "PC", "|- Плагины для обработки звука"),
    ("1091", "PC", "|- Разное (Программы для работы со звуком)"),
    ("828", "OtherMisc", "Материалы для мультимедиа и дизайна"),
    ("1357", "OtherMisc", "|- Авторские работы"),
    ("890", "OtherMisc", "|- Официальные сборники векторных клипартов"),
    ("830", "OtherMisc", "|- Прочие векторные клипарты"),
    ("1290", "OtherMisc", "|- Photostocks"),
    (
        "1962",
        "OtherMisc",
        "|- Дополнения для программ компоузинга и постобработки",
    ),
    ("831", "OtherMisc", "|- Рамки, шаблоны, текстуры и фоны"),
    ("829", "OtherMisc", "|- Прочие растровые клипарты"),
    ("633", "OtherMisc", "|- 3D модели, сцены и материалы"),
    ("1009", "OtherMisc", "|- Футажи"),
    ("1963", "OtherMisc", "|- Прочие сборники футажей"),
    ("1954", "OtherMisc", "|- Музыкальные библиотеки"),
    ("1010", "OtherMisc", "|- Звуковые эффекты"),
    ("1674", "OtherMisc", "|- Библиотеки сэмплов"),
    (
        "2421",
        "OtherMisc",
        "|- Библиотеки и саундбанки для сэмплеров, пресеты для синтезаторов",
    ),
    ("2492", "OtherMisc", "|- Multitracks"),
    ("839", "OtherMisc", "|- Материалы для создания меню и обложек DVD"),
    (
        "1679",
        "OtherMisc",
        "|- Дополнения, стили, кисти, формы, узоры для программ Adobe",
    ),
    ("1011", "OtherMisc", "|- Шрифты"),
    (
        "835",
        "OtherMisc",
        "|- Разное (Материалы для мультимедиа и дизайна)",
    ),
    ("1503", "OtherMisc", "ГИС, системы навигации и карты"),
    ("1507", "OtherMisc", "|- ГИС (Геоинформационные системы)"),
    ("1526", "OtherMisc", "|- Карты, снабженные программной оболочкой"),
    (
        "1508",
        "OtherMisc",
        "|- Атласы и карты современные (после 1950 г.)",
    ),
    ("1509", "OtherMisc", "|- Атласы и карты старинные (до 1950 г.)"),
    (
        "1510",
        "OtherMisc",
        "|- Карты прочие (астрономические, исторические, тематические)",
    ),
    ("1511", "OtherMisc", "|- Встроенная автомобильная навигация"),
    ("1512", "OtherMisc", "|- Garmin"),
    ("1513", "OtherMisc", "|- Ozi"),
    ("1514", "OtherMisc", "|- TomTom"),
    ("1515", "OtherMisc", "|- Navigon / Navitel"),
    ("1516", "OtherMisc", "|- Igo"),
    ("1517", "OtherMisc", "|- Разное - системы навигации и карты"),
    ("285", "PCMobileOther", "Приложения для мобильных устройств"),
    ("2154", "PCMobileAndroid", "|- Приложения для Android"),
    ("1005", "PCMobileOther", "|- Приложения для Java"),
    ("289", "PCMobileOther", "|- Приложения для Symbian"),
    ("290", "PCMobileOther", "|- Приложения для Windows Mobile"),
    ("288", "PCMobileOther", "|- Софт для работы с телефоном"),
    ("292", "PCMobileOther", "|- Прошивки для телефонов"),
    ("291", "PCMobileOther", "|- Обои и темы"),
    ("957", "PCMobileOther", "Видео для мобильных устройств"),
    ("287", "PCMobileOther", "|- Видео для смартфонов и КПК"),
    ("286", "PCMobileOther", "|- Видео в формате 3GP для мобильных"),
    ("1366", "PCMac", "Apple Macintosh"),
    ("1368", "PCMac", "|- Mac OS (для Macintosh)"),
    ("1383", "PCMac", "|- Mac OS (для РС-Хакинтош)"),
    (
        "1394",
        "PCMac",
        "|- Программы для просмотра и обработки видео (Mac OS)",
    ),
    (
        "1370",
        "PCMac",
        "|- Программы для создания и обработки графики (Mac OS)",
    ),
    ("2237", "PCMac", "|- Плагины для программ компании Adobe (Mac OS)"),
    ("1372", "PCMac", "|- Аудио редакторы и конвертеры (Mac OS)"),
    ("1373", "PCMac", "|- Системные программы (Mac OS)"),
    ("1375", "PCMac", "|- Офисные программы (Mac OS)"),
    ("1371", "PCMac", "|- Программы для интернета и сетей (Mac OS)"),
    ("1374", "PCMac", "|- Другие программы (Mac OS)"),
    ("1933", "PCMobileiOS", "iOS"),
    ("1935", "PCMobileiOS", "|- Программы для iOS"),
    ("1003", "PCMobileiOS", "|- Игры для iOS"),
    ("1937", "PCMobileiOS", "|- Разное для iOS"),
    ("2235", "PCMobileiOS", "Видео"),
    ("1908", "PCMobileiOS", "|- Фильмы для iPod, iPhone, iPad"),
    ("864", "PCMobileiOS", "|- Сериалы для iPod, iPhone, iPad"),
    ("863", "PCMobileiOS", "|- Мультфильмы для iPod, iPhone, iPad"),
    ("2535", "PCMobileiOS", "|- Аниме для iPod, iPhone, iPad"),
    (
        "2534",
        "PCMobileiOS",
        "|- Музыкальное видео для iPod, iPhone, iPad",
    ),
    ("2238", "PCMac", "Видео HD"),
    ("1936", "PCMac", "|- Фильмы HD для Apple TV"),
    ("315", "PCMac", "|- Сериалы HD для Apple TV"),
    ("1363", "PCMac", "|- Мультфильмы HD для Apple TV"),
    ("2082", "PCMac", "|- Документальное видео HD для Apple TV"),
    ("2241", "PCMac", "|- Музыкальное видео HD для Apple TV"),
    ("2236", "Audio", "Аудио"),
    ("1909", "AudioAudiobook", "|- Аудиокниги (AAC, ALAC)"),
    ("1927", "AudioLossless", "|- Музыка lossless (ALAC)"),
    ("2240", "Audio", "|- Музыка Lossy (AAC-iTunes)"),
    ("2248", "Audio", "|- Музыка Lossy (AAC)"),
    ("2244", "Audio", "|- Музыка Lossy (AAC) (Singles, EPs)"),
    ("10", "OtherMisc", "Разное (раздачи)"),
    ("865", "OtherMisc", "|- Психоактивные аудиопрограммы"),
    ("1100", "OtherMisc", "|- Аватары, Иконки, Смайлы"),
    (
        "1643",
        "OtherMisc",
        "|- Живопись, Графика, Скульптура, Digital Art",
    ),
    ("848", "OtherMisc", "|- Картинки"),
    ("808", "OtherMisc", "|- Любительские фотографии"),
    ("630", "OtherMisc", "|- Обои"),
    ("1664", "OtherMisc", "|- Фото знаменитостей"),
    ("148", "Audio", "|- Аудио"),
    ("807", "TVOther", "|- Видео"),
    ("147", "Books", "|- Публикации и учебные материалы (тексты)"),
    (
        "847",
        "MoviesOther",
        "|- Трейлеры и дополнительные материалы к фильмам",
    ),
    ("1167", "TVOther", "|- Любительские видеоклипы"),
    ("321", "Other", "|- Отчеты о встречах"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prowlarr::natives::std_cat;

    /// The forums as the original maps them at 3.2: new forums, forums
    /// moved to another category, a forum gone.
    #[test]
    fn the_forums_map_as_the_original_maps_them() {
        let site = site("RuTracker", &serde_json::json!({})).expect("the class");
        let caps = site.capabilities();
        let ids = |tracker: &str| -> Vec<i32> {
            caps.categories
                .map_tracker_to_newznab(tracker)
                .iter()
                .map(|c| c.id)
                .filter(|id| *id < 100000)
                .collect()
        };
        assert_eq!(ids("1277"), [std_cat("TVAnime").id]);
        assert_eq!(ids("926"), [std_cat("TVOther").id]);
        assert_eq!(ids("1171"), [std_cat("TVUHD").id]);
        assert_eq!(ids("1396"), [std_cat("Audio").id]);
        assert!(ids("893").is_empty(), "a forum gone");
    }

    /// `.nl` is a legacy link now: an indexer stored with it searches
    /// `rutracker.org`, as the original's `GetDefaultBaseUrl` gives it.
    #[test]
    fn the_nl_domain_is_a_legacy_link() {
        assert_eq!(SPEC.urls, ["https://rutracker.org/", "https://rutracker.net/"]);
        let base = |url: &str| super::super::base_url_of(&SPEC, &serde_json::json!({ "baseUrl": url }));
        assert_eq!(base("https://rutracker.nl/"), "https://rutracker.org/");
        assert_eq!(base("https://rutracker.net/"), "https://rutracker.net/");
    }

    #[test]
    fn balanced_tags_are_found_as_the_balancing_groups_find_them() {
        assert_eq!(
            balanced("((a) (b (c)) [d]", '(', ')'),
            vec![(1, "(a)".to_string()), (5, "(b (c))".to_string())]
        );
        assert_eq!(move_first_tags("[Tag] (2020) Name [x]"), "(2020) Name [x] [Tag]");
    }

    #[test]
    fn titles_are_rewritten_as_the_original_rewrites_them() {
        // The original's titles of the natives suite's pages (golden
        // `native-rutracker-rss` and the two indexers with options).
        let tv = vec![std_cat("TVHD")];
        let title = "Питт / The Pitt / Сезон: 1 / Серии: 1-2 из 15 (Джон Уэллс) [2025, США, драма, WEB-DLRip 1080p] MVO (HDrezka Studio) + Original + Sub (Rus, Eng)";
        assert_eq!(
            parse_title(title, &tv, false, false, false, false),
            "Питт / The Pitt / S1E1-2 of 15 [2025, США, драма, WEB-DL 1080p] + Original + )"
        );
        assert_eq!(
            parse_title(title, &tv, true, true, false, true),
            "The Pitt / S1E1-2 of 15 [2025, WEB-DL 1080p] + Original + ) RUS"
        );
        assert_eq!(
            parse_title(title, &tv, true, false, true, false),
            "The Pitt / S1E1-2 of 15 + Original + ) [2025, WEB-DL 1080p]"
        );
    }
}
