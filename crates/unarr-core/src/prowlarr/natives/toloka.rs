//! Toloka.to (`Definitions/Toloka.cs`): a semi-private Ukrainian tracker
//! scraped from its `tracker.php` pages, with a login form, its forums as
//! categories and release titles rewritten for Sonarr and Radarr
//! (`TolokaTitleParser`).

use serde_json::Value;

use super::html::Page;
use super::rutracker::{balanced, replace, strip_cyrillic};
use super::util::{self, ACCEPT_HTML};
use super::{map_all, params, Chain, Login, LoginState, ParseError, Side, Site, Spec};
use crate::prowlarr::caps::Capabilities;
use crate::prowlarr::cardigann::http::{self, Request, Response};
use crate::prowlarr::cardigann::parseutil;
use crate::prowlarr::categories::IndexerCategory;
use crate::prowlarr::release::{Protocol, Release, Torrent};
use crate::prowlarr::search::{Criteria, Kind};

static SPEC: Spec = Spec {
    privacy: "semiPrivate",
    ..Spec::torrent("Toloka", &["https://toloka.to/"])
};

pub struct Toloka {
    base_url: String,
    username: String,
    password: String,
    freeleech_only: bool,
    strip_cyrillic_letters: bool,
}

pub fn site(implementation: &str, settings: &Value) -> Option<Box<dyn Site>> {
    if implementation != "Toloka" {
        return None;
    }
    let s = |k: &str| settings[k].as_str().unwrap_or("").to_string();
    Some(Box::new(Toloka {
        base_url: super::base_url_of(&SPEC, settings),
        username: s("username"),
        password: s("password"),
        freeleech_only: settings["freeleechOnly"].as_bool().unwrap_or(false),
        // `TolokaSettings()` sets it; a row without it keeps the default.
        strip_cyrillic_letters: settings["stripCyrillicLetters"].as_bool().unwrap_or(true),
    }))
}

impl Toloka {
    fn login_url(&self) -> String {
        format!("{}login.php", self.base_url)
    }

    /// `GetPagedRequests`.
    fn request(&self, term: &str, categories: &[i32], caps: &Capabilities) -> Request {
        let mut p: Vec<(String, String)> = vec![
            ("o".into(), "1".into()),
            ("s".into(), "2".into()),
            (
                "nm".into(),
                if term.trim().is_empty() {
                    String::new()
                } else {
                    term.replace('-', " ")
                },
            ),
        ];
        if self.freeleech_only {
            p.push(("sds".into(), "1".into()));
        }
        for cat in caps.categories.map_to_trackers(categories) {
            p.push(("f[]".into(), cat));
        }
        let url = format!(
            "{}tracker.php?{}",
            self.base_url,
            http::query_string(&p, encoding_rs::UTF_8, "&")
        );
        util::indexer_request(&url, Some(ACCEPT_HTML))
    }

    fn row(
        &self,
        page: &Page,
        row: super::html::NodeId,
        caps: &Capabilities,
    ) -> Result<Option<Release>, ParseError> {
        let Some(download) = page.q_attr(row, "td:nth-child(6) > a", "href") else {
            // Expects moderation.
            return Ok(None);
        };
        let info = format!(
            "{}{}",
            self.base_url,
            page.q_attr(row, "td:nth-child(3) > a", "href")
                .unwrap_or_default()
        );
        let title = page
            .q_text(row, "td:nth-child(3) > a")
            .map(|t| t.trim().to_string())
            .unwrap_or_default();
        let link = page
            .q_attr(row, "td:nth-child(2) > a", "href")
            .unwrap_or_default();
        let cat = parseutil::get_argument_from_query_string(&link, "f").map_err(ParseError::Other)?;
        let categories = caps.categories.map_tracker_to_newznab(&cat);
        let int =
            |s: Option<String>| parseutil::coerce_int(s.as_deref().unwrap_or("")).map_err(ParseError::Other);
        let seeders = int(page.q_text(row, "td:nth-child(10) > b"))?;
        let peers = seeders
            + int(page
                .q_text(row, "td:nth-child(11) > b")
                .map(|t| t.trim().to_string()))?;
        let added = page
            .q_text(row, "td:nth-child(13)")
            .map(|t| t.trim().to_string())
            .unwrap_or_default();
        let now = crate::prowlarr::cardigann::dates_now();
        let published = crate::prowlarr::cardigann::dates::from_fuzzy_time(&added, None, now)
            .map_err(|e| ParseError::Other(e.to_string()))?;
        let size = parseutil::get_bytes(
            &page
                .q_text(row, "td:nth-child(7)")
                .map(|t| t.trim().to_string())
                .unwrap_or_default(),
        )
        .map_err(ParseError::Other)?;
        let mut down = 1.0;
        if page
            .q(
                row,
                "img[src=\"images/gold.gif\"], img[src=\"images/authors.gif\"]",
            )
            .is_some()
        {
            down = 0.0;
        } else if page.q(row, "img[src=\"images/silver.gif\"]").is_some() {
            down = 0.5;
        } else if page.q(row, "img[src=\"images/bronze.gif\"]").is_some() {
            down = 0.75;
        }
        let mut r = Release::new(Protocol::Torrent);
        r.guid = Some(info.clone());
        r.info_url = Some(info);
        r.download_url = Some(format!("{}{download}", self.base_url));
        r.title = Some(parse_title(&title, &categories, self.strip_cyrillic_letters));
        r.description = Some(title);
        r.categories = categories;
        r.size = Some(size);
        r.grabs = Some(int(page.q_text(row, "td:nth-child(9)"))?);
        r.publish_date = Some(chrono::TimeZone::from_utc_datetime(
            &chrono::Utc,
            &published.naive(),
        ));
        r.torrent = Some(Torrent {
            seeders: Some(seeders),
            peers: Some(peers),
            download_volume_factor: Some(down),
            upload_volume_factor: Some(1.0),
            minimum_ratio: Some(1.0),
            minimum_seed_time: Some(0),
            ..Torrent::default()
        });
        Ok(Some(r))
    }
}

impl Site for Toloka {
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
        let mut term = util::sanitized(c.search_term.as_deref());
        if c.kind == Kind::Tv {
            if let Some(season) = c.season.filter(|s| *s > 0) {
                term.push_str(&format!(" Сезон {season}"));
            }
        }
        Chain::single(self.request(&term, &c.categories, caps))
    }

    fn parse(&self, r: &Response, caps: &Capabilities, side: &mut Side) -> Result<Vec<Release>, ParseError> {
        let page = Page::parse(&r.content());
        let mut out = Vec::new();
        for row in page.qa(page.root(), "table.forumline > tbody > tr[class*=prow]") {
            if let Some(release) = self.row(&page, row, caps)? {
                out.push(release);
            }
        }
        // The session the site may have started anew from the autologin
        // cookie: kept for the downloads and the next searches.
        side.set_cookies = Some((r.cookies.clone(), chrono::Duration::days(30)));
        Ok(out)
    }

    fn login_needed(&self, r: &Response) -> bool {
        !r.content().contains("logout=true")
    }

    fn login(&self, state: &LoginState<'_>) -> Result<Login, ParseError> {
        match state.answers {
            [] => {
                let mut r = util::form_post(
                    &self.login_url(),
                    &[
                        ("username", &self.username),
                        ("password", &self.password),
                        ("autologin", "on"),
                        ("ssl", "on"),
                        ("redirect", ""),
                        ("login", "Вхід"),
                    ],
                );
                r.set_header("Referer", Some(&self.login_url()));
                Ok(Login::Send {
                    request: r,
                    auth: true,
                })
            }
            [.., last] => {
                if self.login_needed(last) {
                    let page = Page::parse(&last.content());
                    let message = page
                        .q(page.root(), "table.forumline table span.gen")
                        .and_then(|n| page.doc.children(n).first().copied())
                        .map(|n| page.doc.text_content(n));
                    return Err(ParseError::Auth(
                        message.unwrap_or_else(|| "Unknown error message, please report.".into()),
                    ));
                }
                Ok(Login::Done(Some(last.cookies.clone())))
            }
        }
    }
}

// --- TolokaTitleParser

const TRIMMED: &[char] = &[
    ' ', '&', ',', '.', '!', '?', '+', '-', '_', '|', '/', '\\', ':', ';', 'ʼ', '`',
];

/// `MoveFirstTagsToEndOfReleaseTitle`, which trims first here.
fn move_first_tags(input: &str) -> String {
    let mut output = input.trim_matches(TRIMMED).to_string();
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

fn is_tv(categories: &[IndexerCategory]) -> bool {
    categories.iter().any(|c| (5000..6000).contains(&c.id))
}

/// `TolokaTitleParser.Parse`.
pub fn parse_title(title: &str, categories: &[IndexerCategory], strip_cyrillic_letters: bool) -> String {
    let mut t = replace(r"(?i)\p{Pd}", title, "-");
    if is_tv(categories) {
        t = replace(r"\s(\d+),(\d+)", &t, " ${1}-${2}");
        t = replace(r"(?i)([\s-])Х+([\)\]])", &t, "${1}XX${2}");
        t = replace(r"(?i)(?:Сезон|Seasons?)\s*[:]*\s+(\d+-\d+)", &t, "S${1}");
        t = replace(
            r"(?i)Сезон\s*[:]*\s+(\d+).+(?:Серії|Серія|Серій|Епізоди?)+\s*[:]*\s+(\d+(?:-\d+)?)\s*з\s*([\w?])",
            &t,
            "S${1}E${2} of ${3}",
        );
        t = replace(
            r"(?i)Сезон\s*[:]*\s+(\d+).+(?:Серії|Серія|Серій|Епізоди?)+\s*[:]*\s+(\d+(?:-\d+)?)",
            &t,
            "S${1}E${2}",
        );
        t = replace(r"(?i)Сезон\s*[:]*\s+(\d+)", &t, "S${1}");
        t = replace(
            r"(?i)(?:Серії|Серія|Серій|Епізоди?)+\s*[:]*\s+(\d+(?:-\d+)?)\s*з\s*([\w?])",
            &t,
            "E${1} of ${2}",
        );
        t = replace(
            r"(?i)(?:Серії|Серія|Серій|Епізоди?)+\s*[:]*\s+(\d+(?:-\d+)?)",
            &t,
            "E${1}",
        );
        t = replace(
            r"(?i)Season\s*[:]*\s+(\d+).+(?:Episodes?)+\s*[:]*\s+(\d+(?:-\d+)?)\s*of\s*([\w?])",
            &t,
            "S${1}E${2} of ${3}",
        );
        t = replace(
            r"(?i)Season\s*[:]*\s+(\d+).+(?:Episodes?)+\s*[:]*\s+(\d+(?:-\d+)?)",
            &t,
            "S${1}E${2}",
        );
        t = replace(r"(?i)Season\s*[:]*\s+(\d+(?:-\d+)?)", &t, "S${1}");
        t = replace(
            r"(?i)(?:Episodes?)+\s*[:]*\s+(\d+(?:-\d+)?)\s*of\s*([\w?])",
            &t,
            "E${1} of ${2}",
        );
        t = replace(r"(?i)(?:Episodes?)+\s*[:]+\s*[:]*\s+(\d+(?:-\d+)?)", &t, "E${1}");
    }
    if strip_cyrillic_letters {
        t = strip_cyrillic(&t);
    }
    t = replace(r"(?i)\b-Rip\b", &t, "Rip");
    t = replace(r"(?i)\bHDTVRip\b", &t, "HDTV");
    t = replace(r"(?i)\bWEB-DLRip\b", &t, "WEB-DL");
    t = replace(r"(?i)\bWEBDLRip\b", &t, "WEB-DL");
    t = replace(r"(?i)\bWEBDL\b", &t, "WEB-DL");
    t = move_first_tags(&t);
    t = replace(r"\(\s*/\s*", &t, "(");
    t = replace(r"\s*/\s*\)", &t, ")");
    t = replace(r"[\[\(]\s*[\)\]]", &t, "");
    t = t.trim_matches(TRIMMED).to_string();
    t = replace(r"\s+", &t, " ");
    t.trim().to_string()
}

/// `SetCapabilities`' forums: id, standard category, the forum's name.
const CATEGORIES: &[(&str, &str, &str)] = &[
    ("117", "Movies", "Українське кіно"),
    ("84", "Movies", "|-Мультфільми і казки"),
    ("42", "Movies", "|-Художні фільми"),
    ("124", "TV", "|-Телесеріали"),
    ("125", "TV", "|-Мультсеріали"),
    ("129", "Movies", "|-АртХаус"),
    ("219", "Movies", "|-Аматорське відео"),
    ("118", "Movies", "Українське озвучення"),
    ("16", "Movies", "|-Фільми"),
    ("32", "TV", "|-Телесеріали"),
    ("19", "Movies", "|-Мультфільми"),
    ("44", "TV", "|-Мультсеріали"),
    ("127", "TVAnime", "|-Аніме"),
    ("55", "Movies", "|-АртХаус"),
    ("94", "MoviesOther", "|-Трейлери"),
    ("144", "Movies", "|-Короткометражні"),
    ("190", "Movies", "Українські субтитри"),
    ("70", "Movies", "|-Фільми"),
    ("192", "TV", "|-Телесеріали"),
    ("193", "Movies", "|-Мультфільми"),
    ("195", "TV", "|-Мультсеріали"),
    ("194", "TVAnime", "|-Аніме"),
    ("196", "Movies", "|-АртХаус"),
    ("197", "Movies", "|-Короткометражні"),
    ("225", "TVDocumentary", "Документальні фільми українською"),
    ("21", "TVDocumentary", "|-Українські наукові документальні фільми"),
    (
        "131",
        "TVDocumentary",
        "|-Українські історичні документальні фільми",
    ),
    ("226", "TVDocumentary", "|-BBC"),
    ("227", "TVDocumentary", "|-Discovery"),
    ("228", "TVDocumentary", "|-National Geographic"),
    ("229", "TVDocumentary", "|-History Channel"),
    ("230", "TVDocumentary", "|-Інші іноземні документальні фільми"),
    ("119", "TVOther", "Телепередачі українською"),
    ("18", "TVOther", "|-Музичне відео"),
    ("132", "TVOther", "|-Телевізійні шоу та програми"),
    ("157", "TVSport", "Український спорт"),
    ("235", "TVSport", "|-Олімпіада"),
    ("170", "TVSport", "|-Чемпіонати Європи з футболу"),
    ("162", "TVSport", "|-Чемпіонати світу з футболу"),
    ("166", "TVSport", "|-Чемпіонат та Кубок України з футболу"),
    ("167", "TVSport", "|-Єврокубки"),
    ("168", "TVSport", "|-Збірна України"),
    ("169", "TVSport", "|-Закордонні чемпіонати"),
    ("54", "TVSport", "|-Футбольне відео"),
    ("158", "TVSport", "|-Баскетбол, хоккей, волейбол, гандбол, футзал"),
    ("159", "TVSport", "|-Бокс, реслінг, бойові мистецтва"),
    ("160", "TVSport", "|-Авто, мото"),
    ("161", "TVSport", "|-Інший спорт, активний відпочинок"),
    ("96", "MoviesHD", "|-Фільми в HD"),
    ("173", "TVHD", "|-Серіали в HD"),
    ("139", "MoviesHD", "|-Мультфільми в HD"),
    ("174", "TVHD", "|-Мультсеріали в HD"),
    ("140", "TVDocumentary", "|-Документальні фільми в HD"),
    ("120", "MoviesDVD", "DVD українською"),
    ("66", "MoviesDVD", "|-Художні фільми та серіали в DVD"),
    ("137", "MoviesDVD", "|-Мультфільми та мультсеріали в DVD"),
    ("137", "TV", "|-Мультфільми та мультсеріали в DVD"),
    ("138", "MoviesDVD", "|-Документальні фільми в DVD"),
    (
        "237",
        "Movies",
        "Відео для мобільних (iOS, Android, Windows Phone)",
    ),
    ("33", "AudioVideo", "Звукові доріжки та субтитри"),
    ("8", "Audio", "Українська музика (lossy)"),
    ("23", "Audio", "|-Поп, Естрада"),
    ("24", "Audio", "|-Джаз, Блюз"),
    ("43", "Audio", "|-Етно, Фольклор, Народна, Бардівська"),
    ("35", "Audio", "|-Інструментальна, Класична та неокласична"),
    ("37", "Audio", "|-Рок, Метал, Альтернатива, Панк, СКА"),
    ("36", "Audio", "|-Реп, Хіп-хоп, РнБ"),
    ("38", "Audio", "|-Електронна музика"),
    ("56", "Audio", "|-Невидане"),
    ("98", "AudioLossless", "Українська музика (lossless)"),
    ("100", "AudioLossless", "|-Поп, Естрада"),
    ("101", "AudioLossless", "|-Джаз, Блюз"),
    ("102", "AudioLossless", "|-Етно, Фольклор, Народна, Бардівська"),
    (
        "103",
        "AudioLossless",
        "|-Інструментальна, Класична та неокласична",
    ),
    ("104", "AudioLossless", "|-Рок, Метал, Альтернатива, Панк, СКА"),
    ("105", "AudioLossless", "|-Реп, Хіп-хоп, РнБ"),
    ("106", "AudioLossless", "|-Електронна музика"),
    ("11", "Books", "Друкована література"),
    ("134", "Books", "|-Українська художня література (до 1991 р.)"),
    ("177", "Books", "|-Українська художня література (після 1991 р.)"),
    ("178", "Books", "|-Зарубіжна художня література"),
    ("179", "Books", "|-Наукова література (гуманітарні дисципліни)"),
    ("180", "Books", "|-Наукова література (природничі дисципліни)"),
    ("183", "Books", "|-Навчальна та довідкова"),
    ("181", "BooksMags", "|-Періодика"),
    ("182", "Books", "|-Батькам та малятам"),
    ("184", "BooksComics", "|-Графіка (комікси, манґа, BD та інше)"),
    ("185", "AudioAudiobook", "Аудіокниги українською"),
    ("135", "AudioAudiobook", "|-Українська художня література"),
    ("186", "AudioAudiobook", "|-Зарубіжна художня література"),
    ("187", "AudioAudiobook", "|-Історія, біографістика, спогади"),
    ("189", "AudioAudiobook", "|-Сирий матеріал"),
    ("9", "PC", "Windows"),
    ("25", "PC", "|-Windows"),
    ("199", "PC", "|-Офіс"),
    ("200", "PC", "|-Антивіруси та безпека"),
    ("201", "PC", "|-Мультимедія"),
    ("202", "PC", "|-Утиліти, обслуговування, мережа"),
    ("239", "PC", "Linux, Mac OS"),
    ("26", "PC", "|-Linux"),
    ("27", "PCMac", "|-Mac OS"),
    ("211", "PCMobileAndroid", "|-Android"),
    ("122", "PCMobileiOS", "|-iOS"),
    ("40", "PCMobileOther", "|-Інші мобільні платформи"),
    ("10", "PCGames", "Ігри українською"),
    ("28", "PCGames", "|-PC ігри"),
    ("259", "PCGames", "|-Mac ігри"),
    ("29", "PCGames", "|-Українізації, доповнення, патчі..."),
    ("30", "PCGames", "|-Мобільні та консольні ігри"),
    ("41", "PCMobileiOS", "|-iOS"),
    ("212", "PCMobileAndroid", "|-Android"),
    ("205", "PCGames", "Переклад ігор українською"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prowlarr::natives::std_cat;

    const LOGGED_IN: &str = "<html><body><a href=\"login.php?logout=true&amp;sid=0123456789abcdef0123456789abcdef\">Вихід</a></body></html>";

    /// `TolokaFixture.should_store_new_session_cookies_from_autologin_response`:
    /// the cookies of a search's answer (the request's, with the new
    /// session the site set) are stored, and no login is needed.
    #[test]
    fn the_session_cookies_of_a_search_are_kept() {
        let site = site(
            "Toloka",
            &serde_json::json!({"username": "someuser", "password": "somepass"}),
        )
        .expect("the class");
        let caps = site.capabilities();
        let mut answer = crate::prowlarr::natives::testing::response(
            "https://toloka.to/tracker.php",
            "text/html",
            LOGGED_IN.as_bytes().to_vec(),
        );
        answer.cookies = vec![
            ("toloka_data".into(), "new-autologin-key".into()),
            ("toloka_sid".into(), "0123456789abcdef0123456789abcdef".into()),
            ("toloka_ssl".into(), "1".into()),
        ];
        assert!(!site.login_needed(&answer));
        let mut side = Side::default();
        site.parse(&answer, &caps, &mut side).expect("the page parses");
        let (cookies, ttl) = side.set_cookies.expect("the cookies stored");
        assert_eq!(cookies, answer.cookies);
        assert_eq!(ttl, chrono::Duration::days(30));
    }

    /// `should_relogin_when_search_page_is_logged_out`.
    #[test]
    fn a_logged_out_page_asks_for_a_login() {
        let site = site("Toloka", &serde_json::json!({})).expect("the class");
        let answer = crate::prowlarr::natives::testing::response(
            "https://toloka.to/tracker.php",
            "text/html",
            "<html><body><a href=\"login.php\">Вхід</a></body></html>"
                .as_bytes()
                .to_vec(),
        );
        assert!(site.login_needed(&answer));
    }

    /// Titles as the original wrote them for the natives suite's pages
    /// (goldens `native-toloka-rss` and `native-toloka-cyrillic-rss`).
    #[test]
    fn titles_are_rewritten_as_the_original_rewrites_them() {
        let tv = vec![std_cat("TV")];
        let title = "Пітт (Сезон 1, серії 1-2 з 15) / The Pitt (Season 1, episodes 1-2) (2025) WEB-DLRip 1080p Ukr/Eng";
        assert_eq!(
            parse_title(title, &tv, true),
            "The Pitt (S1E1-2) (2025) WEB-DL 1080p Ukr/Eng (S1E1-2 of 15)"
        );
        assert_eq!(
            parse_title(title, &tv, false),
            "Пітт (S1E1-2 of 15) / The Pitt (S1E1-2) (2025) WEB-DL 1080p Ukr/Eng"
        );
        let books = vec![std_cat("Books")];
        assert_eq!(
            parse_title("Сергій Жадан - Інтернат (2017) [PDF]", &books, true),
            "(2017) [PDF]"
        );
    }
}
