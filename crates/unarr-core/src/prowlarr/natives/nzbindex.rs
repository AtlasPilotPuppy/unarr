//! NZBIndex (`Definitions/NzbIndex.cs`): a public Usenet search engine
//! with a JSON API.

use serde_json::Value;

use super::gazelle::status_name;
use super::util::{self, ACCEPT_JSON};
use super::{params, std_cat, Chain, ParseError, Side, Site, Spec};
use crate::prowlarr::caps::Capabilities;
use crate::prowlarr::cardigann::http::{self, Response};
use crate::prowlarr::release::{Protocol, Release};
use crate::prowlarr::search::{Criteria, Kind};

static SPEC: Spec = Spec {
    privacy: "public",
    protocol: Protocol::Usenet,
    supports_pagination: true,
    ..Spec::torrent("NzbIndex", &["https://nzbindex.com/"])
};

/// `NzbIndexParser.ParseTitleRegex`.
static TITLE: util::Re = util::Re::new(|| {
    util::regex(r#""(?<title>[^:\/]*?)(?:\.(rar|nfo|mkv|par2|001|nzb|url|zip|r[0-9]{2}))?""#)
});

pub struct NzbIndex {
    base_url: String,
    api_key: String,
}

pub fn site(implementation: &str, settings: &Value) -> Option<Box<dyn Site>> {
    if implementation != "NzbIndex" {
        return None;
    }
    Some(Box::new(NzbIndex {
        base_url: super::base_url_of(&SPEC, settings),
        api_key: settings["apiKey"].as_str().unwrap_or("").to_string(),
    }))
}

impl NzbIndex {
    /// `GetPagedRequests`.
    fn request(&self, term: &str, limit: i32, offset: i32) -> crate::prowlarr::cardigann::http::Request {
        let mut q: Vec<(String, String)> = vec![("max".into(), limit.to_string())];
        if !self.api_key.trim().is_empty() {
            q.push(("key".into(), self.api_key.trim().to_string()));
        }
        if !term.trim().is_empty() {
            q.push(("q".into(), term.to_string()));
        }
        let page = if limit != 0 { offset / limit } else { 0 };
        if page > 0 {
            q.push(("p".into(), page.to_string()));
        }
        let url = format!(
            "{}/api/search?{}",
            self.base_url.trim_end_matches('/'),
            http::query_string(&q, encoding_rs::UTF_8, "&")
        );
        util::indexer_request(&url, Some(ACCEPT_JSON))
    }
}

impl Site for NzbIndex {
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
            ..Capabilities::default()
        };
        // The one category its releases carry.
        caps.categories.add_mapping("1", &std_cat("Other"), None);
        caps
    }

    fn requests(&self, c: &Criteria, _caps: &Capabilities) -> Chain {
        let term = match c.kind {
            Kind::Tv => util::sanitized_tv(c),
            _ => util::sanitized(c.search_term.as_deref()),
        };
        Chain::single(self.request(&term, c.limit.unwrap_or(100), c.offset.unwrap_or(0)))
    }

    fn parse(
        &self,
        r: &Response,
        _caps: &Capabilities,
        _side: &mut Side,
    ) -> Result<Vec<Release>, ParseError> {
        if r.status != 200 {
            return Err(ParseError::Indexer(format!(
                "Unexpected response status {} code from indexer request",
                status_name(r.status)
            )));
        }
        let content_type = r.content_type().unwrap_or("");
        if !content_type.contains(ACCEPT_JSON) {
            return Err(ParseError::Indexer(format!(
                "Unexpected response header {content_type} from indexer request, expected {ACCEPT_JSON}"
            )));
        }
        let json = util::json_of(r.content().as_bytes()).map_err(ParseError::Other)?;
        if util::flag(&json, "error") {
            return Err(ParseError::Indexer(format!(
                "NZBIndex API error: {}",
                util::text(&json, "errorMessage").unwrap_or_default()
            )));
        }
        let mut out = Vec::new();
        let Some(content) = json
            .get("data")
            .and_then(|d| d.get("content"))
            .and_then(Value::as_array)
        else {
            return Ok(out);
        };
        let base = self.base_url.trim_end_matches('/');
        for row in content {
            let id = util::text(row, "id").unwrap_or_default();
            let name = util::text(row, "name").unwrap_or_default();
            let title = util::group(&TITLE, &name, 1).unwrap_or_default();
            if id.trim().is_empty() || title.trim().is_empty() {
                continue;
            }
            let details = format!("{base}/collection/{id}");
            let mut rel = Release::new(Protocol::Usenet);
            rel.guid = Some(details.clone());
            rel.info_url = Some(details);
            rel.download_url = Some(format!("{base}/api/download/{id}.nzb"));
            rel.title = Some(title);
            rel.categories = vec![std_cat("Other")];
            rel.publish_date = util::from_unix(util::int(row, "posted"));
            rel.size = Some(util::int(row, "size"));
            rel.files = Some(util::int(row, "fileCount") as i32);
            out.push(rel);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prowlarr::natives::testing;

    fn nzbindex(key: &str) -> Box<dyn Site> {
        site(
            "NzbIndex",
            &serde_json::json!({"baseUrl": "https://nzbindex.com/", "apiKey": key}),
        )
        .expect("the class")
    }

    /// `NzbIndexFixture.should_parse_search_results`.
    #[test]
    fn nzbindex_parses_search_results() {
        let criteria = Criteria {
            search_term: Some("test".into()),
            ..Criteria::default()
        };
        let releases = testing::fetch(
            nzbindex("").as_ref(),
            "NzbIndex/search.json",
            "application/json",
            &criteria,
        );
        assert_eq!(releases.len(), 2);
        let first = &releases[0];
        assert_eq!(
            first.title.as_deref(),
            Some("Ubuntu Gubuntu 11.10 Unity Edition (64bit)")
        );
        assert_eq!(
            first.download_url.as_deref(),
            Some("https://nzbindex.com/api/download/a1b2c3d4-e5f6-7890-abcd-ef1234567890.nzb")
        );
        assert_eq!(
            first.info_url.as_deref(),
            Some("https://nzbindex.com/collection/a1b2c3d4-e5f6-7890-abcd-ef1234567890")
        );
        assert_eq!(
            first.publish_date.map(|d| d.to_rfc3339()).as_deref(),
            Some("2023-11-14T22:13:20+00:00")
        );
        assert_eq!(first.size, Some(8589934592));
        assert_eq!(first.files, Some(42));
    }

    /// `NzbIndexFixture.should_support_the_category_its_releases_carry`.
    #[test]
    fn nzbindex_supports_the_category_its_releases_carry() {
        let criteria = Criteria {
            search_term: Some("test".into()),
            ..Criteria::default()
        };
        let site = nzbindex("");
        let releases = testing::fetch(
            site.as_ref(),
            "NzbIndex/search.json",
            "application/json",
            &criteria,
        );
        let mut ids: Vec<i32> = releases
            .iter()
            .flat_map(|r| r.categories.iter().map(|c| c.id))
            .collect();
        ids.dedup();
        assert_eq!(ids, [std_cat("Other").id]);
        assert_eq!(site.capabilities().categories.supported(&ids), ids);
    }

    /// `should_build_search_url_without_api_key`, `..._with_api_key`.
    #[test]
    fn nzbindex_sends_its_key_only_when_set() {
        let criteria = Criteria {
            search_term: Some("test".into()),
            limit: Some(25),
            offset: Some(0),
            ..Criteria::default()
        };
        let site = nzbindex("");
        let chain = site.requests(&criteria, &site.capabilities());
        assert_eq!(chain.tiers.len(), 1);
        let url = &chain.first().expect("a request").url;
        assert!(url.contains("/api/search") && !url.contains("key="));
        let site = nzbindex("myapikey");
        let chain = site.requests(&criteria, &site.capabilities());
        assert!(chain.first().expect("a request").url.contains("key=myapikey"));
    }
}
