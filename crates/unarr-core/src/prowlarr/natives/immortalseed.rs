//! ImmortalSeed (`ImmortalSeed.cs`) and XSpeeds (`XSpeeds.cs`): two
//! TS Special Edition sites whose classes are the same scraper of
//! `browse.php`'s `#sortabletable`, a login by `takelogin.php`, and the
//! session's `logout.php` link as the sign of a logged-in page. They
//! differ in the categories sent, the title and date read, and the login
//! (XSpeeds asks its login page first).
//!
//! The helpers the other HTML scrapers of this module's wave share are
//! here too: `ParseUtil`'s numbers and sizes over an optional text.

use std::time::Duration;

use serde_json::Value;

use super::html::Page;
use super::util::{self, Nvc, ACCEPT_HTML};
use super::{map_all, params, Chain, Login, LoginState, ParseError, Side, Site, Spec};
use crate::prowlarr::caps::Capabilities;
use crate::prowlarr::cardigann::http::{Method, Request, Response};
use crate::prowlarr::cardigann::parseutil;
use crate::prowlarr::release::{Protocol, Release, Torrent};
use crate::prowlarr::search::{Criteria, Kind};

// --- the two sites

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Variant {
    ImmortalSeed,
    XSpeeds,
}

static IMMORTALSEED: Spec = Spec {
    rate_limit: Duration::from_secs(5),
    ..Spec::torrent("ImmortalSeed", &["https://immortalseed.me/"])
};
static XSPEEDS: Spec = Spec::torrent("XSpeeds", &["https://www.xspeeds.eu/"]);

pub struct TsSite {
    variant: Variant,
    spec: &'static Spec,
    base_url: String,
    username: String,
    password: String,
    freeleech_only: bool,
}

pub fn site(implementation: &str, settings: &Value) -> Option<Box<dyn Site>> {
    let (variant, spec) = match implementation {
        "ImmortalSeed" => (Variant::ImmortalSeed, &IMMORTALSEED),
        "XSpeeds" => (Variant::XSpeeds, &XSPEEDS),
        _ => return None,
    };
    let (username, password) = util::user_pass(settings);
    Some(Box::new(TsSite {
        variant,
        spec,
        base_url: super::base_url_of(spec, settings),
        username,
        password,
        freeleech_only: settings["freeleechOnly"].as_bool().unwrap_or(false),
    }))
}

impl TsSite {
    fn logged_in(r: &Response) -> bool {
        r.content().contains("logout.php")
    }

    /// The login's error, as each class reads it from the answer.
    fn login_error(&self, r: &Response) -> String {
        match self.variant {
            Variant::ImmortalSeed => "ImmortalSeed Auth Failed".into(),
            Variant::XSpeeds => {
                let page = Page::parse(&r.content());
                let read = |sel: &str| {
                    page.q_text(page.root(), sel)
                        .map(|t| t.trim().replace("\n\t", " "))
                };
                read(".left_side table:nth-of-type(1) tr:nth-of-type(2)")
                    .filter(|t| !t.trim().is_empty())
                    .or_else(|| read("div.notification-body"))
                    .unwrap_or_else(|| "Unknown error message, please report.".into())
            }
        }
    }
}

impl Site for TsSite {
    fn spec(&self) -> &Spec {
        self.spec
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
            ..Capabilities::default()
        };
        match self.variant {
            Variant::ImmortalSeed => map_all(&mut caps, IMMORTALSEED_CATEGORIES),
            Variant::XSpeeds => map_all(&mut caps, XSPEEDS_CATEGORIES),
        }
        caps
    }

    fn requests(&self, c: &Criteria, caps: &Capabilities) -> Chain {
        static SEPARATORS: util::Re = util::Re::new(|| util::regex(r"[ -._]+"));
        let term = match c.kind {
            Kind::Tv => util::sanitized_tv(c),
            _ => util::sanitized(c.search_term.as_deref()),
        };
        let mapped = caps.categories.map_to_trackers(&c.categories);
        let mut p = Nvc::new();
        match self.variant {
            Variant::ImmortalSeed => p.add("category", "0"),
            // `FirstIfSingleOrDefault("0")`: multi category search not supported.
            Variant::XSpeeds => p.add(
                "category",
                if mapped.len() == 1 {
                    mapped[0].clone()
                } else {
                    "0".into()
                },
            ),
        }
        p.add("include_dead_torrents", "yes");
        p.add("sort", "added");
        p.add("order", "desc");
        let term = util::replace_all(&SEPARATORS, &term, " ").trim().to_string();
        if !term.trim().is_empty() {
            p.set("do", "search");
            p.set("keywords", term);
            p.set("search_type", "t_name");
        }
        if self.variant == Variant::ImmortalSeed && !mapped.is_empty() {
            p.set("selectedcats2", mapped.join(","));
        }
        let url = format!("{}browse.php?{}", self.base_url, p.query_string());
        Chain::single(util::indexer_request(&url, Some(ACCEPT_HTML)))
    }

    fn parse(&self, r: &Response, caps: &Capabilities, _side: &mut Side) -> Result<Vec<Release>, ParseError> {
        static IS_DATE: util::Re = util::Re::new(|| util::regex(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2} [AaPp][Mm]"));
        static XS_DATE: util::Re = util::Re::new(|| util::regex(r"\d{2}-\d{2}-\d{4} \d{2}:\d{2}"));
        let page = Page::parse(&r.content());
        let mut out = Vec::new();
        for row in page.qa(
            page.root(),
            "table#sortabletable > tbody > tr:has(a[href*=\"details.php?id=\"])",
        ) {
            let mut down = 1.0;
            if page
                .q(
                    row,
                    "img[title^=\"Free Torrent\"], img[title^=\"Sitewide Free Torrent\"]",
                )
                .is_some()
            {
                down = 0.0;
            } else if page.q(row, "img[title^=\"Silver Torrent\"]").is_some() {
                down = 0.5;
            }
            if self.freeleech_only && down != 0.0 {
                continue;
            }
            let details = page.q(row, "div > a[href*=\"details.php?id=\"]");
            let title_node = match self.variant {
                Variant::ImmortalSeed => page.q(row, ".tooltip-content > div:nth-of-type(1)").or(details),
                Variant::XSpeeds => details,
            };
            let title = title_node.map(|n| page.text(n).trim().to_string());
            let description = page
                .q_text(row, ".tooltip-content > div:nth-of-type(2)")
                .map(|t| t.replace('|', ",").replace(' ', "").trim().to_string());
            let info = details.and_then(|n| page.attr(n, "href"));
            let download = page.q_attr(row, "a[href*=\"download.php\"]", "href");
            let seeders = util::int_of(page.q_text(row, "td:nth-of-type(7)"))?;
            let peers = seeders
                + util::int_of(
                    page.q_text(row, "td:nth-of-type(8)")
                        .map(|t| t.trim().to_string()),
                )?;
            // XSpeeds reads a row without a category link as one without
            // a category; ImmortalSeed's fails on it.
            let category_link = page.q_attr(row, "td:nth-of-type(1) a", "href");
            let cat = match (category_link, self.variant) {
                (Some(link), _) => {
                    parseutil::get_argument_from_query_string(&link, "category").map_err(ParseError::Other)?
                }
                (None, Variant::XSpeeds) => String::new(),
                (None, Variant::ImmortalSeed) => {
                    return Err(ParseError::Other(
                        "Object reference not set to an instance of an object.".into(),
                    ))
                }
            };
            let mut rel = Release::new(Protocol::Torrent);
            rel.guid = info.clone();
            rel.info_url = info;
            rel.download_url = download;
            rel.title = title;
            rel.description = description;
            rel.categories = caps.categories.map_tracker_to_newznab(&cat);
            rel.size = Some(util::bytes_of(
                page.q_text(row, "td:nth-of-type(5)")
                    .map(|t| t.trim().to_string()),
            )?);
            rel.grabs = Some(util::int_of(page.q_text(row, "td:nth-child(6)"))?);
            let (ratio, seed_time) = match self.variant {
                Variant::ImmortalSeed => (1.0, Some(86400)),
                Variant::XSpeeds => (1.0, Some(259200)),
            };
            rel.torrent = Some(Torrent {
                seeders: Some(seeders),
                peers: Some(peers),
                download_volume_factor: Some(down),
                upload_volume_factor: Some(if page.q(row, "img[title^=\"x2 Torrent\"]").is_some() {
                    2.0
                } else {
                    1.0
                }),
                minimum_ratio: Some(ratio),
                minimum_seed_time: seed_time,
                ..Torrent::default()
            });
            // XSpeeds reads a row without the cell as one without a date.
            let added = match (
                page.q_text(row, "td:nth-of-type(2) > div:last-child"),
                self.variant,
            ) {
                (Some(text), _) => text,
                (None, Variant::XSpeeds) => String::new(),
                (None, Variant::ImmortalSeed) => {
                    return Err(ParseError::Other(
                        "Object reference not set to an instance of an object.".into(),
                    ))
                }
            };
            let (re, format) = match self.variant {
                Variant::ImmortalSeed => (&IS_DATE, "yyyy-MM-dd hh:mm tt"),
                Variant::XSpeeds => (&XS_DATE, "dd-MM-yyyy HH:mm"),
            };
            if let Some(found) = util::group(re, added.trim(), 0) {
                rel.publish_date = Some(util::parse_exact(&found, format)?);
            }
            out.push(rel);
        }
        Ok(out)
    }

    fn login_needed(&self, r: &Response) -> bool {
        !Self::logged_in(r)
    }

    fn login(&self, state: &LoginState<'_>) -> Result<Login, ParseError> {
        let take = format!("{}takelogin.php", self.base_url);
        let landing = format!("{}login.php", self.base_url);
        let post = |cookies: Option<&Response>| {
            let mut r = util::form_post(
                &take,
                &[("username", &self.username), ("password", &self.password)],
            );
            if let Some(page) = cookies {
                r.set_cookies(&page.cookies);
            }
            if self.variant == Variant::XSpeeds {
                r.set_header("Referer", Some(&landing));
            }
            r
        };
        match (self.variant, state.answers) {
            (Variant::ImmortalSeed, []) => Ok(Login::Send {
                request: post(None),
                auth: true,
            }),
            (Variant::XSpeeds, []) => {
                let mut r = Request::new(Method::Get, &landing);
                r.allow_auto_redirect = true;
                Ok(Login::Send {
                    request: r,
                    auth: true,
                })
            }
            (Variant::XSpeeds, [landing_page]) => Ok(Login::Send {
                request: post(Some(landing_page)),
                auth: true,
            }),
            (_, [.., last]) => {
                if !Self::logged_in(last) {
                    return Err(ParseError::Auth(self.login_error(last)));
                }
                Ok(Login::Done(Some(last.cookies.clone())))
            }
        }
    }
}

const IMMORTALSEED_CATEGORIES: &[(&str, &str, &str)] = &[
    ("3", "Other", "Nuked"),
    ("32", "TVAnime", "Anime"),
    ("23", "PC", "Apps"),
    ("35", "AudioAudiobook", "Audiobooks"),
    ("31", "TV", "Childrens/Cartoons"),
    ("54", "TVDocumentary", "Documentary - HD"),
    ("53", "TVDocumentary", "Documentary - SD"),
    ("22", "BooksEBook", "Ebooks"),
    ("41", "BooksComics", "Comics"),
    ("46", "BooksMags", "Magazines"),
    ("25", "PCGames", "Games"),
    ("61", "ConsoleNDS", "Games Nintendo"),
    ("26", "PCGames", "Games-PC ISO"),
    ("28", "ConsolePS4", "Games-PSx"),
    ("29", "ConsoleXBox", "Games Xbox"),
    ("49", "PCMobileOther", "Mobile"),
    ("51", "PCMobileAndroid", "Android"),
    ("50", "PCMobileiOS", "IOS"),
    ("52", "PC0day", "Windows"),
    ("59", "MoviesUHD", "Movies-4k"),
    ("60", "MoviesForeign", "Non-English 4k Movies"),
    ("16", "MoviesHD", "Movies HD"),
    ("18", "MoviesForeign", "Movies HD Non-English"),
    ("17", "MoviesSD", "TS/CAM/PPV"),
    ("34", "MoviesForeign", "Movies Low Def Non-English"),
    ("62", "Movies", "Movies-Packs"),
    ("14", "MoviesSD", "Movies-SD"),
    ("33", "MoviesForeign", "Movies SD Non-English"),
    ("30", "AudioOther", "Music"),
    ("37", "AudioLossless", "FLAC"),
    ("36", "AudioMP3", "MP3"),
    ("39", "AudioOther", "Music Other"),
    ("38", "AudioVideo", "Music Video"),
    ("45", "Other", "Other"),
    ("7", "TVSport", "Sports Tv"),
    ("44", "TVSport", "Sports Fitness-Instructional"),
    ("58", "TVSport", "Olympics"),
    ("67", "TVSport", "World Cup"),
    ("47", "TVSD", "TV - 480p"),
    ("64", "TVUHD", "TV - 4K"),
    ("8", "TVHD", "TV - High Definition"),
    ("48", "TVSD", "TV - Standard Definition - x264"),
    ("9", "TVSD", "TV - Standard Definition - XviD"),
    ("63", "TVUHD", "TV Season Packs - 4K"),
    ("4", "TVHD", "TV Season Packs - HD"),
    ("6", "TVSD", "TV Season Packs - SD"),
];

const XSPEEDS_CATEGORIES: &[(&str, &str, &str)] = &[
    ("70", "TVAnime", "Anime"),
    ("113", "TVAnime", "Anime Boxsets"),
    ("112", "MoviesOther", "Anime Movies"),
    ("111", "MoviesOther", "Anime TV"),
    ("150", "PC", "Apps"),
    ("166", "PCMac", "Apps MacOS"),
    ("153", "Books", "Books"),
    ("154", "AudioAudiobook", "Books Audiobooks"),
    ("155", "Books", "Books eBooks & Magazines"),
    ("68", "MoviesOther", "Cams/TS"),
    ("140", "TVDocumentary", "Documentary"),
    ("10", "MoviesDVD", "DVDR"),
    ("109", "MoviesBluRay", "DVDR Bluray Disc"),
    ("131", "TVSport", "Fighting"),
    ("134", "TVSport", "Fighting Boxing"),
    ("133", "TVSport", "Fighting MMA"),
    ("132", "TVSport", "Fighting Wrestling"),
    ("72", "MoviesForeign", "Foreign"),
    ("116", "TVForeign", "Foreign Boxsets"),
    ("114", "MoviesForeign", "Foreign Movies"),
    ("115", "TVForeign", "Foreign TV"),
    ("103", "ConsoleOther", "Games Console"),
    ("105", "ConsoleOther", "Games Console Nintendo"),
    ("104", "ConsolePS4", "Games Console Playstation"),
    ("106", "ConsoleXBox", "Games Console XBOX"),
    ("6", "PCGames", "Games PC"),
    ("108", "PC", "Games PC Linux"),
    ("107", "PCMac", "Games PC Mac"),
    ("11", "Movies", "Movie Boxsets"),
    ("118", "MoviesUHD", "Movie Boxsets 4K"),
    ("162", "MoviesHD", "Movie Boxsets AV1"),
    ("143", "MoviesHD", "Movie Boxsets HD"),
    ("119", "MoviesHD", "Movie Boxsets HEVC"),
    ("144", "MoviesSD", "Movie Boxsets SD"),
    ("12", "Movies", "Movies"),
    ("117", "MoviesUHD", "Movies 4K"),
    ("163", "MoviesHD", "Movies AV1"),
    ("145", "MoviesHD", "Movies HD"),
    ("100", "MoviesHD", "Movies HEVC"),
    ("146", "MoviesSD", "Movies SD"),
    ("13", "Audio", "Music"),
    ("135", "AudioLossless", "Music FLAC"),
    ("151", "Audio", "Music Karaoke"),
    ("136", "Audio", "Music Boxset"),
    ("148", "AudioVideo", "Music Videos"),
    ("9", "Other", "Other"),
    ("125", "Other", "Other Pictures"),
    ("54", "TVOther", "Other Soaps"),
    ("83", "TVOther", "Other Specials"),
    ("139", "TV", "TOTM (Freeleech)"),
    ("138", "TV", "TOTW (x2 upload)"),
    ("139", "Movies", "TOTM (Freeleech)"),
    ("138", "Movies", "TOTW (x2 upload)"),
    ("167", "Movies", "Weekend Deluxe 4K pack"),
    ("20", "TVSport", "Sports"),
    ("88", "TVSport", "Sports/Football"),
    ("86", "TVSport", "Sports/MotorSports"),
    ("89", "TVSport", "Sports/Olympics"),
    ("126", "TV", "TV"),
    ("127", "TVUHD", "TV 4K"),
    ("164", "TVHD", "TV AV1"),
    ("129", "TVHD", "TV HD"),
    ("130", "TVHD", "TV HEVC"),
    ("128", "TVSD", "TV SD"),
    ("149", "TV", "TV Specials"),
    ("21", "TVSD", "TV Boxsets"),
    ("120", "TVUHD", "TV Boxset 4K"),
    ("165", "TVUHD", "TV Boxset AV1"),
    ("76", "TVHD", "TV Boxset HD"),
    ("97", "TVHD", "TV Boxset HEVC"),
    ("147", "TVSD", "TV Boxset SD"),
];

#[cfg(test)]
mod tests {
    use super::super::testing;
    use super::*;

    const ROWS: &str = r#"<table id="sortabletable"><tbody>
<tr><td><a href="browse.php?category=166"><img></a></td>
<td><div><a href="details.php?id=1">Some.App.MacOS</a></div><div>21-12-2026 10:30</div></td>
<td></td><td></td><td>1.5 GB</td><td>3</td><td>10</td><td>2</td>
<td><a href="download.php?id=1">dl</a></td></tr>
<tr><td></td>
<td><div><a href="details.php?id=2">No.Category.Release</a></div></td>
<td></td><td></td><td>700 MB</td><td>1</td><td>4</td><td>0</td>
<td><a href="download.php?id=2">dl</a></td></tr>
</tbody></table>"#;

    /// XSpeeds' releases ask a ratio of 1 and three days' seeding; a row
    /// with no category link or no date is read without them, where the
    /// original failed on it until 3.2.
    #[test]
    fn xspeeds_rows_carry_the_new_rules_and_tolerate_missing_cells() {
        let site = site("XSpeeds", &serde_json::json!({})).expect("the class");
        let caps = site.capabilities();
        let answer = testing::response(
            "https://www.xspeeds.eu/browse.php",
            "text/html",
            ROWS.as_bytes().to_vec(),
        );
        let releases = site
            .parse(&answer, &caps, &mut Side::default())
            .expect("the rows parse");
        assert_eq!(releases.len(), 2);
        let torrent = releases[0].torrent.as_ref().unwrap();
        assert_eq!(torrent.minimum_ratio, Some(1.0));
        assert_eq!(torrent.minimum_seed_time, Some(259200));
        assert!(
            releases[0]
                .categories
                .iter()
                .any(|c| c.id == super::super::std_cat("PCMac").id),
            "{:?}",
            releases[0].categories
        );
        assert!(releases[0].publish_date.is_some());
        assert!(releases[1].categories.is_empty());
        assert!(releases[1].publish_date.is_none());
    }

    /// ImmortalSeed's parser still fails on a row without a category link.
    #[test]
    fn immortalseed_still_fails_on_a_row_without_a_category() {
        let site = site("ImmortalSeed", &serde_json::json!({})).expect("the class");
        let caps = site.capabilities();
        let answer = testing::response(
            "https://immortalseed.me/browse.php",
            "text/html",
            ROWS.replace("<a href=\"browse.php?category=166\"><img></a>", "")
                .into_bytes(),
        );
        assert!(site.parse(&answer, &caps, &mut Side::default()).is_err());
    }
}
