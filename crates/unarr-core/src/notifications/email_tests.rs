//! Email against a mail server of the test's own, which keeps what it is
//! told.

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::email::Settings;
use super::far_end::{connection, now};
use super::{email, Identity, Notifier, TestOutcome};
use crate::db::Db;
use crate::health::{HealthCheck, HealthType};
use crate::sync::Recover;

/// A server without TLS or sign-in; every line it was sent.
async fn mail_server() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let kept = lines.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read).lines();
            write.write_all(b"220 test\r\n").await.unwrap();
            let mut data = false;
            while let Ok(Some(line)) = read.next_line().await {
                kept.lock().recover().push(line.clone());
                let answer: &[u8] = if data {
                    if line != "." {
                        continue;
                    }
                    data = false;
                    b"250 kept\r\n"
                } else if line == "DATA" {
                    data = true;
                    b"354 go on\r\n"
                } else if line == "QUIT" {
                    b"221 bye\r\n"
                } else {
                    b"250 ok\r\n"
                };
                if write.write_all(answer).await.is_err() {
                    break;
                }
            }
        }
    });
    (port, lines)
}

fn settings(port: u16) -> Value {
    json!({
        "server": "127.0.0.1", "port": port, "useEncryption": 2,
        "from": "unarr@example.com", "to": ["a@example.com"],
        "cc": [], "bcc": ["hidden@example.com"],
    })
}

fn notifier(app: &str, settings: Value, flags: &[&str]) -> Notifier {
    let db = Db::open_in_memory_for(crate::Personality::Sonarr).unwrap();
    let provider = connection("Email", settings, flags);
    db.call_blocking(move |conn| crate::store::providers::insert_provider(conn, &provider))
        .unwrap();
    let identity = Identity {
        app_name: app.into(),
        ..Identity::default()
    };
    Notifier::new(db, identity, now() - chrono::Duration::days(1))
}

#[tokio::test]
async fn a_health_issue_is_mailed_to_every_recipient() {
    let (port, lines) = mail_server().await;
    let notifier = notifier("Radarr", settings(port), &["onHealthIssue"]);
    let check = HealthCheck {
        source: "IndexerRssCheck",
        kind: HealthType::Error,
        message: "No indexers".into(),
        wiki_url: String::new(),
    };
    notifier.on_health_issue(&check, now()).await;
    let lines = lines.lock().recover().clone();
    for expected in [
        "MAIL FROM:<unarr@example.com>",
        "RCPT TO:<a@example.com>",
        "RCPT TO:<hidden@example.com>",
        "Subject: Radarr - Health Check Failure",
        "No indexers",
    ] {
        assert!(
            lines.iter().any(|l| l.starts_with(expected)),
            "{expected}: {lines:?}"
        );
    }
    assert!(!lines.iter().any(|l| l.starts_with("Bcc:")), "{lines:?}");
}

#[tokio::test]
async fn the_test_names_the_server_when_it_cannot_be_reached() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let notifier = notifier("Sonarr", settings(port), &[]);
    let TestOutcome::Failures(failures) = email::test(&notifier, &settings(port)).await else {
        panic!("an error");
    };
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].property_name, "Server");
    assert!(failures[0]
        .error_message
        .starts_with("Unable to send test message: "));
}

#[test]
fn the_settings_are_validated_as_the_originals_do() {
    let properties = |v: Value| {
        Settings::from_value(&v)
            .validate()
            .into_iter()
            .map(|f| f.property_name)
            .collect::<Vec<_>>()
    };
    assert_eq!(properties(settings(25)), Vec::<String>::new());
    assert_eq!(
        properties(json!({ "port": 0 })),
        ["Server", "Port", "From", "To", "Cc", "Bcc"]
    );
    let mut bad = settings(25);
    bad["to"] = json!(["nobody"]);
    assert_eq!(properties(bad), ["To"]);
}

#[test]
fn lidarrs_require_encryption_is_the_others_always() {
    let encryption = |v: Value| Settings::from_value(&v).use_encryption;
    assert_eq!(encryption(json!({ "requireEncryption": true })), 1);
    assert_eq!(encryption(json!({ "requireEncryption": false })), 0);
    assert_eq!(encryption(json!({ "useEncryption": 2 })), 2);
}

/// A server that offers no STARTTLS gets neither the password nor the
/// message when encryption is required.
#[tokio::test]
async fn required_encryption_sends_nothing_in_the_clear() {
    let (port, lines) = mail_server().await;
    let mut required = settings(port);
    required.as_object_mut().unwrap().remove("useEncryption");
    required["requireEncryption"] = json!(true);
    required["username"] = json!("user");
    required["password"] = json!("secret");
    let notifier = notifier("Lidarr", required.clone(), &[]);
    assert!(email::send(&notifier, &required, "Album Grabbed", "text")
        .await
        .is_err());
    let lines = lines.lock().recover().clone();
    assert!(
        !lines
            .iter()
            .any(|l| l.starts_with("AUTH") || l.starts_with("MAIL")),
        "{lines:?}"
    );
}

/// STARTTLS with a certificate made for another name, as a relay or a bridge
/// on this machine has.
async fn tls_mail_server() -> u16 {
    use tokio::io::AsyncRead;
    use tokio_rustls::rustls::{crypto::ring, pki_types::PrivateKeyDer, ServerConfig};

    /// The next command, read one line at a time so that nothing of the
    /// handshake is buffered away.
    async fn line<S: AsyncRead + Unpin>(stream: &mut BufReader<S>) -> String {
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap_or(0);
        line.trim_end().to_string()
    }

    let made = rcgen::generate_simple_self_signed(vec!["mail.example".to_string()]).unwrap();
    let key = PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into());
    let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![made.cert.der().clone()], key)
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut plain = BufReader::new(stream);
        plain.write_all(b"220 test\r\n").await.unwrap();
        line(&mut plain).await;
        plain.write_all(b"250-test\r\n250 STARTTLS\r\n").await.unwrap();
        line(&mut plain).await;
        plain.write_all(b"220 go on\r\n").await.unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let Ok(tls) = acceptor.accept(plain.into_inner()).await else {
            return;
        };
        let mut tls = BufReader::new(tls);
        let mut data = false;
        loop {
            let command = line(&mut tls).await;
            let answer: &[u8] = if data {
                if command != "." {
                    continue;
                }
                data = false;
                b"250 kept\r\n"
            } else if command == "DATA" {
                data = true;
                b"354 go on\r\n"
            } else if command == "QUIT" || command.is_empty() {
                let _ = tls.write_all(b"221 bye\r\n").await;
                break;
            } else {
                b"250 ok\r\n"
            };
            if tls.write_all(answer).await.is_err() {
                break;
            }
        }
    });
    port
}

/// *Certificate Validation* lets a local server's certificate through even
/// when it is made for another name.
#[tokio::test]
async fn a_local_certificate_for_another_name_is_let_through() {
    let mut settings = settings(tls_mail_server().await);
    settings["useEncryption"] = json!(1);
    let notifier = notifier("Sonarr", settings.clone(), &[]);
    email::send(&notifier, &settings, "Test Notification", "text")
        .await
        .unwrap();
}
