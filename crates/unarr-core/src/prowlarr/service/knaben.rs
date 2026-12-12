//! Knaben (`Indexers/Definitions/Knaben.cs`): a public meta-search engine
//! with a JSON API, one `POST` per search.

use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Map, Value};

use super::net::{answer_of, is_cloudflare_protected};
use super::{back_off, valid, AnswerError, FetchError, Fetched, NabIndexer, Query, Service};
use crate::prowlarr::caps::Capabilities;
use crate::prowlarr::cardigann::http::{Method, Request, Response};
use crate::prowlarr::categories;
use crate::prowlarr::release::{Protocol, Release, Torrent};
use crate::prowlarr::search::{Criteria, Kind};

const API: &str = "https://api.knaben.org/v1";

/// The site's categories (`SetCapabilities`), id, Newznab name, text.
const CATEGORIES: &[(i64, &str, &str)] = &[
    (1000000, "Audio", "Audio"),
    (1001000, "Audio/MP3", "MP3"),
    (1002000, "Audio/Lossless", "Lossless"),
    (1003000, "Audio/Audiobook", "Audiobook"),
    (1004000, "Audio/Video", "Audio Video"),
    (1005000, "Audio/Other", "Radio"),
    (1006000, "Audio/Other", "Audio Other"),
    (2000000, "TV", "TV"),
    (2001000, "TV/HD", "TV HD"),
    (2002000, "TV/SD", "TV SD"),
    (2003000, "TV/UHD", "TV UHD"),
    (2004000, "TV/Documentary", "Documentary"),
    (2005000, "TV/Foreign", "TV Foreign"),
    (2006000, "TV/Sport", "Sport"),
    (2007000, "TV/Other", "Cartoon"),
    (2008000, "TV/Other", "TV Other"),
    (3000000, "Movies", "Movies"),
    (3001000, "Movies/HD", "Movies HD"),
    (3002000, "Movies/SD", "Movies SD"),
    (3003000, "Movies/UHD", "Movies UHD"),
    (3004000, "Movies/DVD", "Movies DVD"),
    (3005000, "Movies/Foreign", "Movies Foreign"),
    (3006000, "Movies/Foreign", "Movies Bollywood"),
    (3007000, "Movies/3D", "Movies 3D"),
    (3008000, "Movies/Other", "Movies Other"),
    (4000000, "PC", "PC"),
    (4001000, "PC/Games", "Games"),
    (4002000, "PC/0day", "Software"),
    (4003000, "PC/Mac", "Mac"),
    (4004000, "PC/ISO", "Unix"),
    (5000000, "XXX", "XXX"),
    (5001000, "XXX/x264", "XXX Video"),
    (5002000, "XXX/ImageSet", "XXX ImageSet"),
    (5003000, "XXX/Other", "XXX Games"),
    (5004000, "XXX/Other", "XXX Hentai"),
    (5005000, "XXX/Other", "XXX Other"),
    (6000000, "TV/Anime", "Anime"),
    (6001000, "TV/Anime", "Anime Subbed"),
    (6002000, "TV/Anime", "Anime Dubbed"),
    (6003000, "TV/Anime", "Anime Dual audio"),
    (6004000, "TV/Anime", "Anime Raw"),
    (6005000, "Audio/Video", "Music Video"),
    (6006000, "Books/Other", "Literature"),
    (6007000, "Audio/Other", "Music"),
    (6008000, "TV/Anime", "Anime non-english translated"),
    (7000000, "Console", "Console"),
    (7001000, "Console/PS4", "PS4"),
    (7002000, "Console/PS3", "PS3"),
    (7003000, "Console/PS3", "PS2"),
    (7004000, "Console/PS3", "PS1"),
    (7005000, "Console/PS Vita", "PS Vita"),
    (7006000, "Console/PSP", "PSP"),
    (7007000, "Console/XBox 360", "Xbox 360"),
    (7008000, "Console/XBox", "Xbox"),
    (7009000, "Console/NDS", "Switch"),
    (7010000, "Console/NDS", "NDS"),
    (7011000, "Console/Wii", "Wii"),
    (7012000, "Console/WiiU", "WiiU"),
    (7013000, "Console/3DS", "3DS"),
    (7014000, "Console/Wii", "GameCube"),
    (7015000, "Console/Other", "Other"),
    (8000000, "PC/Mobile-Other", "Mobile"),
    (8001000, "PC/Mobile-Android", "Android"),
    (8002000, "PC/Mobile-iOS", "IOS"),
    (8003000, "PC/Mobile-Other", "PC Other"),
    (9000000, "Books", "Books"),
    (9001000, "Books/EBook", "EBooks"),
    (9002000, "Books/Comics", "Comics"),
    (9003000, "Books/Mags", "Magazines"),
    (9004000, "Books/Technical", "Technical"),
    (9005000, "Books/Other", "Books Other"),
    (10000000, "Other", "Other"),
    (10001000, "Other/Misc", "Other Misc"),
];

/// `Knaben.SetCapabilities`.
pub fn capabilities() -> Capabilities {
    let mut caps = Capabilities {
        search: vec!["q".into()],
        tv: vec!["q".into(), "season".into(), "ep".into()],
        movie: vec!["q".into()],
        music: vec!["q".into()],
        book: vec!["q".into()],
        ..Capabilities::default()
    };
    for (id, name, desc) in CATEGORIES {
        if let Some(cat) = categories::by_name(name) {
            caps.categories.add_mapping(&id.to_string(), &cat, Some(desc));
        }
    }
    caps
}

pub use crate::prowlarr::natives::util::sanitized;

/// `KnabenRequestGenerator.CreateRequest`.
pub fn request(criteria: &Criteria) -> Request {
    let term = match criteria.kind {
        Kind::Tv => {
            let episode = crate::prowlarr::cardigann::engine::episode_search_string(criteria);
            format!("{} {episode}", sanitized(criteria.search_term.as_deref()))
                .trim()
                .to_string()
        }
        _ => sanitized(criteria.search_term.as_deref()),
    };
    let mut body = Map::new();
    body.insert("order_by".into(), json!("date"));
    body.insert("order_direction".into(), json!("desc"));
    body.insert("from".into(), json!(0));
    body.insert("size".into(), json!(100));
    body.insert("hide_unsafe".into(), json!(true));
    let query = term.trim();
    if !query.is_empty() {
        body.insert("search_type".into(), json!("100%"));
        body.insert("search_field".into(), json!("title"));
        body.insert("query".into(), json!(query));
    }
    let cats = capabilities().categories.map_to_trackers(&criteria.categories);
    if !cats.is_empty() {
        let mut ids: Vec<i64> = Vec::new();
        for c in cats {
            if let Ok(n) = c.parse::<i64>() {
                if !ids.contains(&n) {
                    ids.push(n);
                }
            }
        }
        body.insert("categories".into(), json!(ids));
    }
    let mut r = Request::new(Method::Post, API);
    r.allow_auto_redirect = true;
    r.set_header("Accept", Some("application/json"));
    r.body = Some((
        "application/json".into(),
        Value::Object(body).to_string().into_bytes(),
    ));
    r
}

/// `KnabenParser.ParseResponse`.
pub fn parse(response: &Response) -> Result<Vec<Release>, String> {
    if response.status != 200 {
        return Err(format!(
            "Unexpected response status {} code from indexer request",
            crate::indexers::reason_phrase(response.status).replace(' ', "")
        ));
    }
    let content_type = response.content_type().unwrap_or("");
    if !content_type.contains("application/json") {
        return Err(format!(
            "Unexpected response header {content_type} from indexer request, expected application/json"
        ));
    }
    let parsed: Value = serde_json::from_slice(&response.data).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let hits = match parsed.get("hits").or_else(|| parsed.get("Hits")) {
        Some(Value::Array(h)) => h.clone(),
        _ => return Ok(out),
    };
    let caps = capabilities();
    for hit in hits {
        let field = |name: &str| hit.get(name).filter(|v| !v.is_null());
        let text = |name: &str| field(name).and_then(Value::as_str).map(str::to_string);
        let seeders = field("seeders").and_then(Value::as_i64).unwrap_or(0) as i32;
        if seeders <= 0 {
            continue;
        }
        let leechers = field("peers").and_then(Value::as_i64).unwrap_or(0) as i32;
        let date = text("date");
        let published = date.as_deref().filter(|d| !d.trim().is_empty()).and_then(|d| {
            let with_zone = if has_zone(d) {
                d.to_string()
            } else {
                format!("{d}+01:00")
            };
            DateTime::parse_from_rfc3339(&with_zone)
                .ok()
                .map(|t| t.with_timezone(&Utc))
        });
        let mut release = Release::new(Protocol::Torrent);
        release.guid = text("details");
        release.title = text("title");
        release.info_url = text("details");
        release.download_url = text("link").filter(|l| !l.trim().is_empty());
        let mut cats = Vec::new();
        for id in field("categoryId")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for c in caps.categories.map_tracker_to_newznab(&id.to_string()) {
                if !cats.contains(&c) {
                    cats.push(c);
                }
            }
        }
        release.categories = cats;
        release.size = Some(field("bytes").and_then(Value::as_i64).unwrap_or(0));
        release.publish_date = published;
        release.torrent = Some(Torrent {
            magnet_url: text("magnetUrl").filter(|m| !m.trim().is_empty()),
            info_hash: text("hash"),
            seeders: Some(seeders),
            peers: Some(leechers + seeders),
            download_volume_factor: Some(0.0),
            upload_volume_factor: Some(1.0),
            ..Torrent::default()
        });
        out.push(release);
    }
    Ok(out)
}

fn has_zone(d: &str) -> bool {
    let b = d.as_bytes();
    b.len() >= 6
        && matches!(b[b.len() - 6], b'+' | b'-')
        && b[b.len() - 3] == b':'
        && [1, 2, 4, 5].iter().all(|&i| b[b.len() - 6 + i].is_ascii_digit())
}

impl Service {
    /// `FetchReleases` for Knaben.
    pub(crate) async fn fetch_knaben(
        &self,
        indexer: &NabIndexer,
        criteria: &Criteria,
        now: DateTime<Utc>,
    ) -> Result<Fetched, FetchError> {
        let mut out = Fetched {
            search_type: Some(criteria.search_type.clone()),
            ..Fetched::default()
        };
        if criteria.offset.is_some_and(|o| o > 0) {
            return Ok(out);
        }
        if criteria.unsupported_by(&capabilities()) {
            return Ok(out);
        }
        match self.knaben_page(indexer, criteria).await {
            Ok((answer, releases)) => {
                self.store_cookies(indexer.id, Some(&[]), Some(now + Duration::days(30)))
                    .await;
                out.queries.push(Query {
                    answer: Some(answer),
                    results: releases.len(),
                });
                out.releases = releases
                    .into_iter()
                    .filter(|r| valid(r, criteria.interactive, &indexer.name))
                    .collect();
                out.complete = true;
                self.record_success(indexer.id).await;
            }
            Err(e) => {
                if let FetchError::Answered(answer, _) = &e {
                    out.queries.push(Query {
                        answer: Some((**answer).clone()),
                        results: 0,
                    });
                }
                tracing::warn!("{}: {}", indexer.name, e.message());
                self.record_failure(indexer.id, back_off(&e), now).await;
            }
        }
        let mut seen = std::collections::HashSet::new();
        for r in &mut out.releases {
            r.complete(indexer.id, &indexer.name, "public", indexer.priority);
        }
        out.releases.retain(|r| seen.insert(r.guid.clone()));
        Ok(out)
    }

    pub(crate) async fn knaben_page(
        &self,
        indexer: &NabIndexer,
        criteria: &Criteria,
    ) -> Result<(super::Answer, Vec<Release>), FetchError> {
        let ctx = Self::context(indexer, StdDuration::from_secs(2));
        let mut request = request(criteria);
        request.suppress_http_error = true;
        if let Some(t) = indexer.query_timeout.filter(|t| *t > 0) {
            request.timeout = Some(StdDuration::from_secs(t.clamp(2, 600) as u64));
        }
        let response = self
            .execute_with_retries(&request, &ctx, criteria.short_timeout())
            .await?;
        if is_cloudflare_protected(&response) {
            return Err(FetchError::Answered(
                Box::new(answer_of(&response)),
                AnswerError::Cloudflare,
            ));
        }
        if response.status == 429 {
            return Err(FetchError::Answered(
                Box::new(answer_of(&response)),
                AnswerError::TooManyRequests,
            ));
        }
        if response.has_server_error() {
            return Err(FetchError::Answered(
                Box::new(answer_of(&response)),
                AnswerError::Server,
            ));
        }
        let answer = answer_of(&response);
        match parse(&response) {
            Ok(r) => Ok((answer, r)),
            Err(m) => Err(FetchError::Answered(Box::new(answer), AnswerError::Indexer(m))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_terms_are_sanitized() {
        assert_eq!(
            sanitized(Some("Spider–Man: No Way Home!")),
            "Spider-Man No Way Home"
        );
        assert_eq!(sanitized(Some("Bob’s Burgers")), "Bob's Burgers");
    }

    #[test]
    fn dates_without_a_zone_are_central_european() {
        assert!(has_zone("2026-12-01T18:00:00+00:00"));
        assert!(!has_zone("2026-11-30T18:00:00"));
    }
}
