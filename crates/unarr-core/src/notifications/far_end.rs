//! The far end of a connection, for the tests: a local server that keeps
//! each request it receives and answers as the test wants.

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::{Identity, Notifier};
use crate::db::Db;
use crate::model::{Provider, ProviderKind};
use crate::sync::Recover;

pub(super) fn now() -> DateTime<Utc> {
    "2026-12-24T09:00:00Z".parse().unwrap()
}

/// One request, as it came.
#[derive(Debug, Clone)]
pub(super) struct Request {
    /// `POST /path?query`.
    pub line: String,
    pub headers: HeaderMap,
    pub body: String,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// A value of a form, decoded.
    pub fn form(&self, name: &str) -> String {
        let url = reqwest::Url::parse(&format!("http://form/?{}", self.body)).unwrap();
        let value = url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v);
        value.unwrap_or_else(|| panic!("no {name}")).into_owned()
    }
}

pub(super) struct FarEnd {
    pub url: String,
    pub port: u16,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl FarEnd {
    /// `answer` gives the status and the body for a request's line.
    pub async fn new(answer: impl Fn(&str) -> (u16, String) + Clone + Send + Sync + 'static) -> FarEnd {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let kept = requests.clone();
        let app = axum::Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| async move {
                let line = format!("{method} {uri}");
                let (status, text) = answer(&line);
                kept.lock().recover().push(Request {
                    line,
                    headers,
                    body: String::from_utf8(body.to_vec()).unwrap(),
                });
                (StatusCode::from_u16(status).unwrap(), text)
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        FarEnd {
            url: format!("http://127.0.0.1:{port}"),
            port,
            requests,
        }
    }

    /// What came since the last call.
    pub fn requests(&self) -> Vec<Request> {
        std::mem::take(&mut *self.requests.lock().recover())
    }
}

pub(super) fn identity(app: &str) -> Identity {
    Identity {
        instance_name: format!("{app} 4K"),
        app_name: app.into(),
        ..Identity::default()
    }
}

/// A connection asking for every event of `flags`.
pub(super) fn connection(implementation: &str, settings: Value, flags: &[&str]) -> Provider {
    Provider {
        kind: ProviderKind::Notification,
        id: 1,
        name: implementation.into(),
        implementation: implementation.into(),
        config_contract: format!("{implementation}Settings"),
        settings,
        tags: Vec::new(),
        attributes: flags.iter().map(|f| (f.to_string(), json!(true))).collect(),
    }
}

/// The notifier of `app` over `db`, its hosts at the far end.
pub(super) fn notifier_over(db: Db, app: &str, far_end: &FarEnd) -> Notifier {
    let notifier = Notifier::new(db, identity(app), now() - chrono::Duration::days(1));
    notifier.set_upstreams(crate::metadata::Upstreams::mock(&far_end.url));
    notifier
}

/// The same over a new database with one connection.
pub(super) fn notifier(app: &str, far_end: &FarEnd, connection: Provider) -> Notifier {
    let personality = match app {
        "Radarr" => crate::Personality::Radarr,
        "Prowlarr" => crate::Personality::Prowlarr,
        _ => crate::Personality::Sonarr,
    };
    let db = Db::open_in_memory_for(personality).unwrap();
    db.call_blocking(move |conn| crate::store::providers::insert_provider(conn, &connection))
        .unwrap();
    notifier_over(db, app, far_end)
}

/// How often the connection has failed in a row.
pub(super) async fn escalation(notifier: &Notifier) -> i64 {
    notifier
        .statuses
        .status(1)
        .await
        .map_or(0, |s| s.escalation_level)
}
