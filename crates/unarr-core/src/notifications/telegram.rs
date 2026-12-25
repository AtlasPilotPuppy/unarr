//! Telegram, after the originals' `Telegram`, `TelegramProxy` and
//! `TelegramSettings`: each event is one message a bot sends to a chat,
//! its title in bold, with links to the metadata sites the connection
//! picks. The four applications share the code but for two things: Lidarr
//! and Prowlarr have neither links nor the instance's name, and word a
//! failed test otherwise.
//!
//! The request is the originals' form. *Differs*, unseen by Telegram: they
//! send a form with a value above 1,024 bytes as `multipart/form-data`,
//! which its API reads the same.

use serde_json::{json, Value};

use super::{transport_message, Identity, Notifier, TestOutcome};
use crate::indexers::request::escape_data_string;
use crate::model::Series;
use crate::movies::model::Movie;
use crate::validation::ValidationFailure;
use crate::Personality;

const URL: &str = "https://api.telegram.org";

/// `TelegramSettings`.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub bot_token: String,
    pub chat_id: String,
    pub topic_id: Option<i64>,
    pub send_silently: bool,
    pub include_app_name_in_title: bool,
    /// Sonarr's and Radarr's, as `metadata_links`.
    pub include_instance_name_in_title: bool,
    /// The application's own `MetadataLinkType`s.
    pub metadata_links: Vec<i64>,
}

impl Settings {
    pub fn from_value(v: &Value) -> Settings {
        let text = |key: &str| v[key].as_str().unwrap_or("").to_string();
        let flag = |key: &str| v[key].as_bool().unwrap_or(false);
        Settings {
            bot_token: text("botToken"),
            chat_id: text("chatId"),
            topic_id: v["topicId"].as_i64(),
            send_silently: flag("sendSilently"),
            include_app_name_in_title: flag("includeAppNameInTitle"),
            include_instance_name_in_title: flag("includeInstanceNameInTitle"),
            metadata_links: v["metadataLinks"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default(),
        }
    }

    /// `TelegramSettingsValidator`.
    pub fn validate(&self, personality: Personality) -> Vec<ValidationFailure> {
        let mut f = Vec::new();
        for (property, value) in [("BotToken", &self.bot_token), ("ChatId", &self.chat_id)] {
            if value.trim().is_empty() {
                f.push(ValidationFailure::setting_not_empty(property, json!(value)));
            }
        }
        if let Some(topic) = self.topic_id.filter(|t| *t <= 1) {
            f.push(ValidationFailure::setting(
                "TopicId",
                "Topic ID must be greater than 1 or empty",
                json!(topic),
            ));
        }
        // `Enum.IsDefined(typeof(MetadataLinkType), link)`.
        let defined = if personality == Personality::Radarr {
            0..=2
        } else {
            0..=3
        };
        for link in self.metadata_links.iter().filter(|l| !defined.contains(*l)) {
            f.push(ValidationFailure::setting(
                "MetadataLinks",
                &format!("MetadataLink is not valid: {link}"),
                Value::Null,
            ));
        }
        f
    }

    /// The title as the settings want it: `Sonarr - Episode Grabbed - 4K`.
    fn title(&self, title: &str, identity: &Identity) -> String {
        let mut out = String::new();
        if self.include_app_name_in_title {
            out.push_str(&format!("{} - ", identity.app_name));
        }
        out.push_str(title);
        if self.include_instance_name_in_title {
            out.push_str(&format!(" - {}", identity.instance_name));
        }
        out
    }
}

/// `TelegramLink`.
pub(crate) struct Link {
    label: &'static str,
    url: String,
}

fn link(label: &'static str, url: String) -> Link {
    Link { label, url }
}

/// An IMDb id worth a link.
fn imdb(id: &Option<String>) -> Option<&str> {
    id.as_deref().filter(|id| !id.trim().is_empty())
}

/// Sonarr's `GetLinks`: the chosen sites that know the series, in the
/// order they were chosen.
fn series_links(settings: &Settings, series: &Series) -> Vec<Link> {
    let tvdb = Some(series.tvdb_id).filter(|id| *id > 0);
    let site = |kind: &i64| match kind {
        0 => imdb(&series.imdb_id).map(|id| link("IMDb", format!("https://www.imdb.com/title/{id}"))),
        1 => tvdb.map(|id| link("TVDb", format!("http://www.thetvdb.com/?tab=series&id={id}"))),
        2 => (series.tv_maze_id > 0).then(|| {
            link(
                "TVMaze",
                format!("http://www.tvmaze.com/shows/{}/_", series.tv_maze_id),
            )
        }),
        3 => tvdb.map(|id| link("Trakt", format!("http://trakt.tv/search/tvdb/{id}?id_type=show"))),
        _ => None,
    };
    settings.metadata_links.iter().filter_map(site).collect()
}

/// Radarr's, for a movie.
fn movie_links(settings: &Settings, movie: &Movie) -> Vec<Link> {
    let (tmdb, imdb) = (movie.metadata.tmdb_id, imdb(&movie.metadata.imdb_id));
    let site = |kind: &i64| match kind {
        0 => (tmdb > 0).then(|| link("TMDb", format!("https://www.themoviedb.org/movie/{tmdb}"))),
        1 => imdb.map(|id| link("IMDb", format!("https://www.imdb.com/title/{id}"))),
        2 => imdb.map(|id| link("Trakt", format!("https://trakt.tv/movies/{id}"))),
        _ => None,
    };
    settings.metadata_links.iter().filter_map(site).collect()
}

/// An event without links: `title` is the originals' constant, unbranded.
pub(crate) async fn send(
    notifier: &Notifier,
    settings: &Value,
    title: &str,
    message: &str,
) -> Result<(), String> {
    let settings = Settings::from_value(settings);
    post(notifier, &settings, title, message, &[])
        .await
        .map_err(Failure::message)
}

/// An event of a series, with its links when there is one.
pub(crate) async fn send_series(
    notifier: &Notifier,
    settings: &Value,
    title: &str,
    message: &str,
    series: Option<&Series>,
) -> Result<(), String> {
    let settings = Settings::from_value(settings);
    let links = series.map_or_else(Vec::new, |s| series_links(&settings, s));
    post(notifier, &settings, title, message, &links)
        .await
        .map_err(Failure::message)
}

/// An event of a movie, with its links.
pub(crate) async fn send_movie(
    notifier: &Notifier,
    settings: &Value,
    title: &str,
    message: &str,
    movie: &Movie,
) -> Result<(), String> {
    let settings = Settings::from_value(settings);
    let links = movie_links(&settings, movie);
    post(notifier, &settings, title, message, &links)
        .await
        .map_err(Failure::message)
}

/// Whether the application is Sonarr or Radarr, whose messages end with
/// their links and a new line.
fn with_links(identity: &Identity) -> bool {
    matches!(identity.app_name.as_str(), "Sonarr" | "Radarr")
}

/// `HttpUtility.HtmlEncode`, as measured with .NET: the five characters of
/// the markup, Latin-1's upper half and what lies beyond the BMP by number.
pub(crate) fn html_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\u{a0}'..='\u{ff}' | '\u{10000}'.. => out.push_str(&format!("&#{};", u32::from(c))),
            _ => out.push(c),
        }
    }
    out
}

/// What a message that was not taken ends in: the originals' exceptions.
enum Failure {
    /// `HttpException`: the status, its message and the answer's body.
    Http {
        status: u16,
        message: String,
        body: String,
    },
    /// `WebException`, by its status: no answer, or not all of it.
    Web {
        status: &'static str,
        message: &'static str,
    },
    /// Any other: a connection refused, a name that does not resolve.
    Other(String),
}

impl Failure {
    /// What the log is told, Telegram's own reason included.
    fn message(self) -> String {
        match self {
            Failure::Http { message, body, .. } => match description(&body) {
                Some(reason) => format!("{message}: {reason}"),
                None => message,
            },
            Failure::Web { message, .. } => message.to_string(),
            Failure::Other(message) => message,
        }
    }
}

/// `TelegramError.Description`.
fn description(body: &str) -> Option<String> {
    let error: Value = serde_json::from_str(body).ok()?;
    error["description"].as_str().map(str::to_string)
}

/// `TelegramProxy.SendNotification`.
async fn post(
    notifier: &Notifier,
    settings: &Settings,
    title: &str,
    message: &str,
    links: &[Link],
) -> Result<(), Failure> {
    let identity = notifier.identity();
    let title = settings.title(title, &identity);
    let mut text = format!("<b>{}</b>\n{}", html_encode(&title), html_encode(message));
    if with_links(&identity) {
        text.push('\n');
        for Link { label, url } in links {
            text.push_str(&format!("<a href=\"{url}\">{}</a>\n", html_encode(label)));
        }
    }
    let silent = if settings.send_silently { "True" } else { "False" };
    let topic = settings.topic_id.map(|t| t.to_string()).unwrap_or_default();
    let form = [
        ("chat_id", settings.chat_id.as_str()),
        ("parse_mode", "HTML"),
        ("text", &text),
        ("disable_notification", silent),
        ("message_thread_id", &topic),
    ]
    .map(|(name, value)| format!("{name}={}", escape_data_string(value)))
    .join("&");
    let url = notifier.upstream_url(&format!("{URL}/bot{}/sendmessage", settings.bot_token));
    let response = notifier
        .http()
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                Failure::Web {
                    status: "Timeout",
                    message: "Http request timed out",
                }
            } else {
                Failure::Other(transport_message(&e))
            }
        })?;
    let status = response.status();
    if !status.is_client_error() && !status.is_server_error() {
        return Ok(());
    }
    let body = crate::http::read_text(response, 64 << 10)
        .await
        .map_err(|_| Failure::Web {
            status: "ReceiveFailure",
            message: "Failed to read complete http response",
        })?;
    Err(Failure::Http {
        status: status.as_u16(),
        message: crate::downloadclients::http_error_message(status, "POST", &url),
        body,
    })
}

/// `TelegramProxy.Test`: a message, and which setting is to blame when it
/// does not arrive.
pub(crate) async fn test(notifier: &Notifier, settings: &Value) -> TestOutcome {
    let settings = Settings::from_value(settings);
    let identity = notifier.identity();
    let app = &identity.app_name;
    let site = if app == "Radarr" {
        link("Radarr.video", "https://radarr.video".into())
    } else {
        link("Sonarr.tv", "https://sonarr.tv".into())
    };
    let body = format!("This is a test message from {app}");
    let sent = post(notifier, &settings, "Test Notification", &body, &[site]).await;
    // Lidarr and Prowlarr do not have the localised texts.
    let localized = with_links(&identity);
    let unable = |reason: &str| {
        if localized {
            format!("Unable to connect: {reason}")
        } else {
            reason.to_string()
        }
    };
    let failure = match sent {
        Ok(()) => return TestOutcome::Failures(Vec::new()),
        Err(Failure::Web { status, message }) if localized => ValidationFailure::error(
            "Connection",
            &format!("Unable to connect to Telegram API. Server connection failed: ({status}) {message}"),
        ),
        Err(Failure::Web { status, message }) => {
            ValidationFailure::error("Connection", &format!("{status}: {message}"))
        }
        Err(Failure::Http {
            status: 400,
            message,
            body,
        }) => {
            // An answer that is not Telegram's: the originals fail to read
            // it, and that error escapes.
            let Some(reason) = description(&body) else {
                return TestOutcome::Error(message);
            };
            let lower = reason.to_lowercase();
            let property = if lower.contains("chat not found")
                || lower.contains("group chat was upgraded to a supergroup chat")
            {
                "ChatId"
            } else if lower.contains("message thread not found") {
                "TopicId"
            } else {
                "BotToken"
            };
            ValidationFailure::error(property, &unable(&reason))
        }
        Err(Failure::Http { message, .. } | Failure::Other(message)) => {
            tracing::error!(error = %message, "unable to send test message");
            let text = if localized {
                unable(&message)
            } else {
                "Unable to send test message".to_string()
            };
            ValidationFailure::error("BotToken", &text)
        }
    };
    TestOutcome::Failures(vec![failure])
}
