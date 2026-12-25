//! Email, after the originals' `Email` and `EmailSettings`: a plain-text
//! message per event over SMTP, its subject the event's title behind the
//! application's name, its body the event's message.

use std::time::Duration;

use lettre::message::header::ContentType;
use lettre::message::Mailbox;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use serde_json::{json, Value};

use super::{Notifier, TestOutcome};
use crate::validation::ValidationFailure;

/// `SmtpClient.Timeout`.
const TIMEOUT: Duration = Duration::from_secs(10);

/// `EmailEncryptionType`.
const ENCRYPTION_ALWAYS: i64 = 1;
const ENCRYPTION_NEVER: i64 = 2;

/// The port on which the connection is TLS from its first byte.
const SMTPS_PORT: i64 = 465;

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub server: String,
    pub port: i64,
    pub use_encryption: i64,
    pub username: String,
    pub password: String,
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
}

impl Settings {
    pub fn from_value(v: &Value) -> Settings {
        let text = |key: &str| v[key].as_str().unwrap_or("").to_string();
        let list = |key: &str| {
            v[key]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default()
        };
        Settings {
            server: text("server"),
            port: v["port"].as_i64().unwrap_or(587),
            // Lidarr's settings have a `requireEncryption` checkbox
            // instead, which asks for what `Always` does.
            use_encryption: v["useEncryption"].as_i64().unwrap_or_else(|| {
                if v["requireEncryption"].as_bool().unwrap_or(false) {
                    ENCRYPTION_ALWAYS
                } else {
                    0
                }
            }),
            username: text("username"),
            password: text("password"),
            from: text("from"),
            to: list("to"),
            cc: list("cc"),
            bcc: list("bcc"),
        }
    }

    /// `EmailSettingsValidator`.
    pub fn validate(&self) -> Vec<ValidationFailure> {
        let mut f = Vec::new();
        if self.server.trim().is_empty() {
            f.push(ValidationFailure::setting_not_empty("Server", json!(self.server)));
        }
        if !(1..=65535).contains(&self.port) {
            f.push(ValidationFailure::setting(
                "Port",
                &format!("'Port' must be between 1 and 65535. You entered {}.", self.port),
                json!(self.port),
            ));
        }
        if self.from.trim().is_empty() {
            f.push(ValidationFailure::setting_not_empty("From", json!(self.from)));
        }
        let lists = [("To", &self.to), ("Cc", &self.cc), ("Bcc", &self.bcc)];
        for (property, addresses) in lists {
            for address in addresses.iter().filter(|a| !is_address(a)) {
                f.push(ValidationFailure::setting(
                    property,
                    &format!("'{property}' is not a valid email address."),
                    json!(address),
                ));
            }
        }
        if lists.iter().all(|(_, addresses)| addresses.is_empty()) {
            for (property, _) in lists {
                f.push(ValidationFailure::setting_not_empty(property, json!([])));
            }
        }
        f
    }
}

/// FluentValidation's `EmailAddress()`: one `@`, neither first nor last.
fn is_address(address: &str) -> bool {
    match address.find('@') {
        Some(at) => at > 0 && at + 1 < address.len() && address.rfind('@') == Some(at),
        None => false,
    }
}

fn mailbox(kind: &str, address: &str) -> Result<Mailbox, String> {
    address
        .parse()
        .map_err(|e| format!("{kind} email address '{address}' invalid: {e}"))
}

fn message(settings: &Settings, subject: &str, body: &str) -> Result<Message, String> {
    let mut email = Message::builder()
        .from(mailbox("From", &settings.from)?)
        .subject(subject)
        .header(ContentType::TEXT_PLAIN);
    for address in &settings.to {
        email = email.to(mailbox("To", address)?);
    }
    for address in &settings.cc {
        email = email.cc(mailbox("CC", address)?);
    }
    for address in &settings.bcc {
        email = email.bcc(mailbox("BCC", address)?);
    }
    email.body(body.to_string()).map_err(|e| e.to_string())
}

/// The transport the settings describe. `lenient` is what
/// `ShouldByPassValidationError` says of the server.
fn transport(settings: &Settings, lenient: bool) -> Result<AsyncSmtpTransport<Tokio1Executor>, String> {
    let server = settings.server.trim();
    let port = u16::try_from(settings.port).map_err(|e| e.to_string())?;
    let parameters = || {
        TlsParameters::builder(server.to_string())
            .dangerous_accept_invalid_certs(lenient)
            // rustls checks the name apart from the chain.
            .dangerous_accept_invalid_hostnames(lenient)
            .build_rustls()
            .map_err(|e| e.to_string())
    };
    let implicit = settings.port == SMTPS_PORT;
    let tls = match settings.use_encryption {
        ENCRYPTION_NEVER => Tls::None,
        _ if implicit => Tls::Wrapper(parameters()?),
        ENCRYPTION_ALWAYS => Tls::Required(parameters()?),
        _ => Tls::Opportunistic(parameters()?),
    };
    let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(server)
        .port(port)
        .tls(tls)
        .timeout(Some(TIMEOUT));
    if !settings.username.trim().is_empty() {
        builder = builder.credentials(Credentials::new(
            settings.username.clone(),
            settings.password.clone(),
        ));
    }
    Ok(builder.build())
}

async fn deliver(notifier: &Notifier, settings: &Settings, title: &str, body: &str) -> Result<(), String> {
    let subject = format!("{} - {title}", notifier.identity().app_name);
    let email = message(settings, &subject, body)?;
    let lenient = notifier.certificate_let_through(settings.server.trim()).await;
    transport(settings, lenient)?
        .send(email)
        .await
        .map(|_| ())
        .map_err(|e| error_text(&e))
}

/// The error with its causes: lettre names only the kind of failure.
fn error_text(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    text
}

/// One event's message; `title` without the application's name.
pub(crate) async fn send(
    notifier: &Notifier,
    settings: &Value,
    title: &str,
    body: &str,
) -> Result<(), String> {
    deliver(notifier, &Settings::from_value(settings), title, body).await
}

pub(crate) async fn test(notifier: &Notifier, settings: &Value) -> TestOutcome {
    const BODY: &str = "Success! You have properly configured your email notification settings";
    match send(notifier, settings, "Test Notification", BODY).await {
        Ok(()) => TestOutcome::Failures(Vec::new()),
        Err(reason) => {
            tracing::error!(error = %reason, "unable to send test email");
            TestOutcome::Failures(vec![ValidationFailure::error(
                "Server",
                &format!("Unable to send test message: {reason}"),
            )])
        }
    }
}
