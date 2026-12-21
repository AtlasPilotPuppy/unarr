//! The shared parity points of issue #186: what every personality's
//! Discord and webhook requests look like on the wire, and the texts their
//! failures and tests carry.

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::model::{Provider, ProviderKind};

fn now() -> DateTime<Utc> {
    "2026-12-21T09:00:00Z".parse().unwrap()
}

/// The client the notifier sends through, as production builds it.
fn client() -> reqwest::Client {
    let db = Db::open_in_memory_for(crate::Personality::Sonarr).unwrap();
    Notifier::new(db, Identity::default(), now()).http().clone()
}

/// A server answering every request with `status` (and `extra` headers),
/// handing back each request as it came: head and body.
async fn server(
    status: &'static str,
    extra: &'static str,
) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            // Read the head, then as much body as it announces.
            loop {
                let n = socket.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().to_string())
                        })
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    if body.len() >= length {
                        break;
                    }
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&buf).to_string());
            let answer =
                format!("HTTP/1.1 {status}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    (url, rx)
}

fn definition(implementation: &str, settings: Value) -> NotificationDefinition {
    NotificationDefinition::from_provider(&Provider {
        kind: ProviderKind::Notification,
        id: 1,
        name: implementation.into(),
        implementation: implementation.into(),
        config_contract: format!("{implementation}Settings"),
        settings,
        tags: Vec::new(),
        attributes: json!({}),
    })
}

fn identity(app: &str, instance: &str) -> Identity {
    Identity {
        instance_name: instance.into(),
        app_name: app.into(),
        machine_name: "nas".into(),
        ..Identity::default()
    }
}

fn failures(outcome: TestOutcome) -> Vec<String> {
    match outcome {
        TestOutcome::Failures(f) => f.into_iter().map(|f| f.error_message).collect(),
        TestOutcome::Error(e) => panic!("unexpected error {e}"),
    }
}

#[tokio::test]
async fn an_error_status_reads_as_the_originals_http_exception() {
    let (url, _seen) = server("404 Not Found", "").await;
    let settings = webhook::Settings::from_value(&json!({"url": format!("{url}/hook"), "method": 1}));
    let Err(SendError::Status(404, message)) = webhook::send(&client(), &settings, &json!({})).await else {
        panic!("a 404 is an error");
    };
    assert_eq!(
        message,
        format!("Unable to post to webhook: HTTP request failed: [404:NotFound] [POST] at [{url}/hook]")
    );
    // Discord's exception says no more than "Unable to post payload".
    let settings = discord::Settings::from_value(&json!({"webHookUrl": format!("{url}/hook")}));
    let Err(SendError::Status(404, message)) = discord::send(&client(), &settings, &json!({})).await else {
        panic!("a 404 is an error");
    };
    assert_eq!(message, "Unable to post payload");
}

#[tokio::test]
async fn a_redirect_is_the_answer() {
    let (url, mut seen) = server("301 Moved Permanently", "Location: /elsewhere\r\n").await;
    let settings = webhook::Settings::from_value(&json!({"url": format!("{url}/hook"), "method": 1}));
    assert!(webhook::send(&client(), &settings, &json!({"a": 1}))
        .await
        .is_ok());
    let first = seen.recv().await.unwrap();
    assert!(first.starts_with("POST /hook "), "{first}");
    // Nothing follows it: the original's requests leave AllowAutoRedirect off.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(seen.try_recv().is_err());
}

#[tokio::test]
async fn bodies_are_indented_as_the_originals_to_json() {
    let (url, mut seen) = server("200 OK", "").await;
    let payload = json!({"eventType": "Test", "series": {"id": 1, "tags": []}});
    let settings = webhook::Settings::from_value(&json!({"url": format!("{url}/hook"), "method": 1}));
    webhook::send(&client(), &settings, &payload).await.ok().unwrap();
    let request = seen.recv().await.unwrap();
    let body = request.split_once("\r\n\r\n").unwrap().1;
    assert_eq!(
        body,
        "{\n  \"eventType\": \"Test\",\n  \"series\": {\n    \"id\": 1,\n    \"tags\": []\n  }\n}"
    );
    let settings = discord::Settings::from_value(&json!({"webHookUrl": format!("{url}/hook")}));
    discord::send(&client(), &settings, &json!({"content": "x"}))
        .await
        .ok()
        .unwrap();
    let request = seen.recv().await.unwrap();
    assert!(
        request.ends_with("\r\n\r\n{\n  \"content\": \"x\"\n}"),
        "{request}"
    );
}

#[tokio::test]
async fn the_discord_test_names_the_application() {
    let (url, mut seen) = server("200 OK", "").await;
    let def = definition("Discord", json!({"webHookUrl": format!("{url}/hook")}));
    // A name whose first word is not the application's.
    let outcome = discord::test(&client(), &def, &identity("Sonarr", "4K Sonarr"), now()).await;
    assert!(failures(outcome).is_empty());
    let request = seen.recv().await.unwrap();
    assert!(
        request.contains("\"content\": \"Test message from Sonarr posted at "),
        "{request}"
    );

    let (url, _seen) = server("404 Not Found", "").await;
    let def = definition("Discord", json!({"webHookUrl": format!("{url}/hook")}));
    let outcome = discord::test(&client(), &def, &identity("Sonarr", "Sonarr"), now()).await;
    assert_eq!(
        failures(outcome),
        ["Unable to send test message: Unable to post payload"]
    );
}

#[tokio::test]
async fn prowlarrs_webhook_test_wraps_its_failure_once() {
    let (url, _seen) = server("404 Not Found", "").await;
    let def = definition("Webhook", json!({"url": format!("{url}/hook"), "method": 1}));
    let id = identity("Prowlarr", "Prowlarr");
    let ctx = Context {
        identity: &id,
        application_url: "",
        tags: &[],
        now: now(),
    };
    let outcome = webhook::test(&client(), &def, &ctx).await;
    assert_eq!(
        failures(outcome),
        [format!(
            "Unable to post to webhook: HTTP request failed: [404:NotFound] [POST] at [{url}/hook]"
        )]
    );
}

#[test]
fn discord_field_lists_the_settings_lack_take_the_originals_defaults() {
    use crate::Personality::*;
    let bare = json!({"webHookUrl": "http://discord.test/hook"});
    let s = discord::Settings::for_app(&bare, Sonarr);
    assert_eq!(s.grab_fields, (0..13).collect::<Vec<_>>());
    assert_eq!(s.import_fields, (0..13).collect::<Vec<_>>());
    assert_eq!(s.manual_interaction_fields, (0..10).collect::<Vec<_>>());
    let s = discord::Settings::for_app(&bare, Radarr);
    assert_eq!(s.grab_fields, (0..14).collect::<Vec<_>>());
    // Every import field but the custom formats (14, 15).
    assert_eq!(s.import_fields, (0..14).collect::<Vec<_>>());
    assert_eq!(s.manual_interaction_fields, (0..11).collect::<Vec<_>>());
    let s = discord::Settings::for_app(&bare, Lidarr);
    assert_eq!((s.grab_fields.len(), s.import_fields.len()), (13, 10));
    let s = discord::Settings::for_app(&bare, Prowlarr);
    assert_eq!(s.grab_fields, (0..6).collect::<Vec<_>>());
    // A list that is there, even empty, is kept.
    let chosen = json!({"webHookUrl": "http://x", "grabFields": [], "importFields": [3]});
    let s = discord::Settings::for_app(&chosen, Sonarr);
    assert!(s.grab_fields.is_empty());
    assert_eq!(s.import_fields, [3]);
    assert_eq!(s.manual_interaction_fields.len(), 10);
}

#[tokio::test]
async fn an_error_message_names_no_credentials_of_the_url() {
    let (url, _seen) = server("404 Not Found", "").await;
    let with_credentials = url.replace("http://", "http://me:mySecret@");
    let settings =
        webhook::Settings::from_value(&json!({"url": format!("{with_credentials}/hook"), "method": 1}));
    let Err(SendError::Status(404, message)) = webhook::send(&client(), &settings, &json!({})).await else {
        panic!("a 404 is an error");
    };
    assert!(
        !message.contains("mySecret") && !message.contains("me@"),
        "{message}"
    );
    assert!(message.ends_with(&format!("at [{url}/hook]")), "{message}");
}
