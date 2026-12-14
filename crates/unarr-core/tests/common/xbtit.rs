//! An xbtit tracker as the tests play it (issue #12): the hand-made
//! definition `unarr-xbtit` of `tests/fixtures/prowlarr/cardigann-timeout`,
//! its form login, and a torrents page of thousands of rows made here, as
//! Il Corsaro Blu sends one (all its torrents, some MB): a `<select>` left
//! open above the rows and an `<option>` in each of them.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use axum::extract::Request;
use axum::http::{header, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use serde_json::json;
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::prowlarr::definitions::Definitions;
use unarr_core::prowlarr::service::{NabIndexer, Service};
use unarr_core::{Db, Personality};

pub const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/prowlarr/cardigann-timeout"
);

fn file(name: &str) -> String {
    std::fs::read_to_string(format!("{FIXTURE}/{name}")).unwrap()
}

/// The torrents page: `rows` rows of an xbtit `table.lista`, each with
/// its tooltip, after a search form whose category select is never
/// closed, and with an option in each row.
pub fn torrents(rows: usize) -> String {
    let mut p = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">\n\
         <html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>Torrents</title></head><body>\n\
         <div id=\"userbar\"><a href=\"logout.php\">Logout</a></div>\n\
         <form name=\"torrent_search\" action=\"index.php\" method=\"get\"><select name=\"category\">",
    );
    for c in [0, 13, 14, 19, 25, 48] {
        p.push_str(&format!("<option value=\"{c}\">Categoria {c}</option>"));
    }
    p.push_str(
        "</form>\n<div class=\"b-content\"><table width=\"100%\"><tbody><tr><td>\
         <table class=\"lista\" width=\"100%\"><tbody>\n<tr><td class=\"header\">Cat.</td>\
         <td class=\"header\">Nome</td><td class=\"header\">Dl</td><td class=\"header\">Aggiunto</td>\
         <td class=\"header\">S</td><td class=\"header\">L</td><td class=\"header\">C</td>\
         <td class=\"header\">Magnet</td><td class=\"header\">Dim.</td><td class=\"header\">Ins.</td></tr>\n",
    );
    for i in 0..rows {
        let hash = format!("{:040x}", (i as u128).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let date = if i % 3 == 0 {
            format!("{} hours ago", i % 23 + 1)
        } else {
            format!("{:02}/{:02}/2026", i % 28 + 1, i % 12 + 1)
        };
        let tip: String = (0..12)
            .map(|k| format!("<b>Campo {k}</b>: valore descrittivo {k} del torrent {i}<br/>"))
            .collect();
        let escaped = tip.replace('<', "&lt;").replace('>', "&gt;");
        let category = [13, 19, 48, 14, 25][i % 5];
        let gold = if i % 7 == 0 {
            "<img src=\"images/gold.gif\" alt=\"gold\"/>"
        } else {
            ""
        };
        p.push_str(&format!(
            "<tr><td class=\"lista\"><a href=\"index.php?page=torrents&amp;category={category}\">\
             <img src=\"images/categories/c{category}.png\" alt=\"Cat\"/></a></td>\
             <td class=\"lista\"><a href=\"index.php?page=torrent-details&amp;id={hash}\" \
             onmouseover=\"return overlib('{escaped}');\" title=\"Vedi dettagli\">Film {i} (2021) 1080p \
             H264 ITA ENG AC3 5 1 Stagione 1 Episodio {e} [WEB DL]</a><div class=\"tip\">{tip}</div></td>\
             <td class=\"lista\"><a href=\"download.php?id={hash}&amp;f=t{i}.torrent\">\
             <img src=\"images/download.gif\" alt=\"dl\"/></a></td><td class=\"lista\">{date}</td>\
             <td class=\"lista\">{s}</td><td class=\"lista\">{l}</td><td class=\"lista\">{g}</td>\
             <td class=\"lista\"><a href=\"magnet:?xt=urn:btih:{hash}&amp;dn=Film+{i}\">\
             <img src=\"images/magnet.gif\" alt=\"magnet\"/></a></td><td class=\"lista\">{size}.{d} GB</td>\
             <td class=\"lista\">{gold}<option value=\"{i}\">{i}</option></td></tr>\n",
            e = i % 20 + 1,
            s = i % 500 + 1,
            l = i % 50,
            g = i % 1000,
            size = i % 9 + 1,
            d = i % 10,
        ));
    }
    p.push_str("</tbody></table></td></tr></tbody></table></div></body></html>");
    p
}

/// The site: its login page until the form is posted, then the torrents
/// page of `rows` rows for any search.
pub async fn serve(rows: usize) -> String {
    let page = Arc::new(torrents(rows));
    let site = move |request: Request| {
        let page = page.clone();
        async move {
            let html = |s: String| ([(header::CONTENT_TYPE, "text/html; charset=UTF-8")], s).into_response();
            let logged_in = request
                .headers()
                .get(header::COOKIE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|c| c.contains("session=fixture"));
            if request.method() == Method::POST {
                return (
                    StatusCode::FOUND,
                    [
                        (header::LOCATION, "/index.php"),
                        (header::SET_COOKIE, "session=fixture; path=/"),
                    ],
                )
                    .into_response();
            }
            let query = request.uri().query().unwrap_or("").to_string();
            let response: Response = match (logged_in, query.contains("page=torrents")) {
                (true, true) => html((*page).clone()),
                (true, false) => html(file("index.html")),
                (false, _) => html(file("login.html")),
            };
            response
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, Router::new().fallback(site)).await.unwrap() });
    base
}

/// A service whose only way out is the site, and the indexer of
/// `unarr-xbtit` with this query timeout.
pub async fn setup(rows: usize, query_timeout: i64) -> (Arc<Service>, NabIndexer) {
    let base = serve(rows).await;
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    let http = unarr_core::http::Clients::new(Personality::Prowlarr);
    let service = Service::shared(db, http.client, http.no_redirect);
    service.set_rate_limit(Duration::ZERO);
    service.set_upstream(Some(base));
    service.set_definitions(Arc::new(Definitions::from_dir(FIXTURE)));
    let provider = Provider {
        kind: ProviderKind::Indexer,
        id: 1,
        name: "Unarr Xbtit".into(),
        implementation: "Cardigann".into(),
        config_contract: "CardigannSettings".into(),
        settings: json!({
            "definitionFile": "unarr-xbtit",
            "extraFieldData": {"username": "fixture", "password": "fixture"},
            "baseSettings": {"queryTimeout": query_timeout},
        }),
        tags: Vec::new(),
        attributes: json!({"enable": true, "priority": 25}),
    };
    (service, NabIndexer::from_provider(&provider).unwrap())
}
