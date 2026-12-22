//! An in-memory ring of recent log events, so the `log` endpoint and the
//! UI's System > Logs page have something to show. Installed as a
//! `tracing_subscriber` layer by the daemon.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::Context;
use tracing_subscriber::Layer;

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub id: i64,
    pub time: DateTime<Utc>,
    /// `fatal`, `error`, `warn`, `info`, `debug`, `trace`, as the API spells them.
    pub level: &'static str,
    pub logger: String,
    pub message: String,
    pub exception: Option<String>,
    /// The .NET type the original's exception would have
    /// (`System.Net.Http.HttpRequestException`), when one is known.
    pub exception_type: Option<String>,
}

#[derive(Clone, Default)]
pub struct LogBuffer {
    inner: Arc<Mutex<Inner>>,
    /// Whose rules cleanse what is kept (`crate::cleanse::cleanse_for`).
    personality: Option<unarr_core::Personality>,
}

#[derive(Default)]
struct Inner {
    next_id: i64,
    entries: VecDeque<LogEntry>,
}

const CAPACITY: usize = 2000;

impl LogBuffer {
    pub fn new() -> LogBuffer {
        LogBuffer::default()
    }

    /// Whose rules cleanse what is kept; `None` for the shared ones alone.
    pub fn personality(&self) -> Option<unarr_core::Personality> {
        self.personality
    }

    /// The recent lines of `personality`, cleansed with its original's rules.
    pub fn for_personality(personality: unarr_core::Personality) -> LogBuffer {
        LogBuffer {
            personality: Some(personality),
            ..LogBuffer::default()
        }
    }

    pub fn push(&self, level: &'static str, logger: &str, message: String, exception: Option<String>) {
        self.push_at(Utc::now(), level, logger, message, exception, None);
    }

    fn push_at(
        &self,
        time: DateTime<Utc>,
        level: &'static str,
        logger: &str,
        message: String,
        exception: Option<String>,
        exception_type: Option<String>,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.next_id += 1;
        let entry = LogEntry {
            id: inner.next_id,
            time,
            level,
            logger: logger.to_string(),
            message,
            exception,
            exception_type,
        };
        if inner.entries.len() >= CAPACITY {
            inner.entries.pop_front();
        }
        inner.entries.push_back(entry);
    }

    /// `ClearLog`: the lines gone; ids keep counting.
    pub fn clear(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .clear();
    }

    /// Newest first.
    pub fn entries(&self) -> Vec<LogEntry> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.entries.iter().rev().cloned().collect()
    }
}

/// An event's message, with its other fields after it, its `error` and
/// the `exception_type` of that error.
#[derive(Default)]
pub(crate) struct MessageVisitor {
    pub(crate) message: String,
    pub(crate) error: Option<String>,
    pub(crate) exception_type: Option<String>,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => self.message = format!("{value:?}"),
            "error" => self.error = Some(format!("{value:?}")),
            "exception_type" => self.exception_type = Some(format!("{value:?}")),
            name => {
                if !self.message.is_empty() {
                    self.message.push(' ');
                }
                self.message.push_str(&format!("{name}={value:?}"));
            }
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "message" => self.message = value.to_string(),
            "error" => self.error = Some(value.to_string()),
            "exception_type" => self.exception_type = Some(value.to_string()),
            name => {
                if !self.message.is_empty() {
                    self.message.push(' ');
                }
                self.message.push_str(&format!("{name}={value}"));
            }
        }
    }
}

/// A log event taken out of `tracing`, to be kept or handed on.
#[derive(Debug, Clone)]
pub struct Record {
    pub time: DateTime<Utc>,
    pub level: tracing::Level,
    pub logger: String,
    pub message: String,
    pub error: Option<String>,
    /// The .NET type of `error` in the original, from the event's
    /// `exception_type` field: kept only with an `error`.
    pub exception_type: Option<String>,
}

impl Record {
    /// The event, cleansed with the rules both originals have.
    pub fn from_event(event: &Event<'_>) -> Record {
        Record::from_event_for(event, None)
    }

    /// The event, cleansed with the rules of `personality`'s original.
    pub fn from_event_for(event: &Event<'_>, personality: Option<unarr_core::Personality>) -> Record {
        let meta = event.metadata();
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        Record {
            time: Utc::now(),
            level: *meta.level(),
            logger: meta.target().to_string(),
            // `CleanseLogMessage`: here, so that neither the recent lines nor
            // the files ever hold what it removes.
            message: crate::cleanse::cleanse_for(personality, &visitor.message).into_owned(),
            exception_type: visitor.exception_type.filter(|_| visitor.error.is_some()),
            error: visitor
                .error
                .map(|e| crate::cleanse::cleanse_for(personality, &e).into_owned()),
        }
    }
}

impl LogBuffer {
    /// Keep an event, at the time it was logged.
    pub fn record(&self, record: &Record) {
        let level = match record.level {
            tracing::Level::ERROR => "error",
            tracing::Level::WARN => "warn",
            tracing::Level::INFO => "info",
            tracing::Level::DEBUG => "debug",
            tracing::Level::TRACE => "trace",
        };
        self.push_at(
            record.time,
            level,
            &record.logger,
            record.message.clone(),
            record.error.clone(),
            record.exception_type.clone(),
        );
    }
}

impl<S: Subscriber> Layer<S> for LogBuffer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        self.record(&Record::from_event_for(event, self.personality));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is kept is cleansed with the rules of the personality the
    /// buffer is for: Radarr 7 takes out an email address, Sonarr's pin
    /// does not.
    #[test]
    fn the_recent_lines_are_cleansed_as_their_personality_does() {
        use tracing_subscriber::layer::SubscriberExt;
        for (buffer, kept) in [
            (
                LogBuffer::for_personality(unarr_core::Personality::Radarr),
                "Sending email to (removed)@example.com failed",
            ),
            (
                LogBuffer::for_personality(unarr_core::Personality::Sonarr),
                "Sending email to me@example.com failed",
            ),
        ] {
            crate::callsites::never_cache_interest();
            let subscriber = tracing_subscriber::registry().with(buffer.clone());
            tracing::subscriber::with_default(subscriber, || {
                tracing::info!("Sending email to me@example.com failed");
            });
            assert_eq!(buffer.entries()[0].message, kept);
        }
    }

    /// An error's type, given as `exception_type`, is kept with the error
    /// and is not part of the message; without an error there is none.
    #[test]
    fn the_type_of_an_error_is_kept_with_it() {
        use tracing_subscriber::layer::SubscriberExt;
        let buffer = LogBuffer::new();
        crate::callsites::never_cache_interest();
        let subscriber = tracing_subscriber::registry().with(buffer.clone());
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(
                client = "QBittorrent 1",
                error = "Name or service not known (qbittorrent.invalid:8080)",
                exception_type = "System.Net.Http.HttpRequestException",
                "unable to retrieve queue and history items"
            );
            tracing::warn!(
                exception_type = "System.Net.Http.HttpRequestException",
                "no error"
            );
        });
        let entries = buffer.entries();
        let without = &entries[0];
        assert_eq!(without.message, "no error");
        assert_eq!((&without.exception, &without.exception_type), (&None, &None));
        let with = &entries[1];
        assert_eq!(
            with.message,
            "unable to retrieve queue and history items client=QBittorrent 1"
        );
        assert_eq!(
            with.exception.as_deref(),
            Some("Name or service not known (qbittorrent.invalid:8080)")
        );
        assert_eq!(
            with.exception_type.as_deref(),
            Some("System.Net.Http.HttpRequestException")
        );
    }

    #[test]
    fn keeps_newest_first_and_bounded() {
        let buf = LogBuffer::new();
        for i in 0..(CAPACITY + 5) {
            buf.push("info", "test", format!("m{i}"), None);
        }
        let entries = buf.entries();
        assert_eq!(entries.len(), CAPACITY);
        assert_eq!(entries[0].message, format!("m{}", CAPACITY + 4));
        assert!(entries[0].id > entries[1].id);
    }
}
