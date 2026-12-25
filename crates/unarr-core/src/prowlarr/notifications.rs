//! Prowlarr's notifications: the same connections as the other
//! personalities' (Discord, the webhook...), with Prowlarr's events. The
//! health, health restored, application update and test messages go
//! through the shared notifier, which words them as Prowlarr's when the
//! identity is Prowlarr's; the grab, which only Prowlarr has, is here
//! (`NotificationService.Handle(IndexerDownloadEvent)`, `Discord.OnGrab`,
//! `WebhookBase.BuildGrabPayload`, `CustomScript.OnGrab`).

use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};

use crate::model::Provider;
use crate::notifications::script::Variables;
use crate::notifications::{
    custom_script, discord, email, telegram, webhook, Context, Kind, NotificationDefinition, Notifier,
    TestOutcome,
};
use crate::validation::ValidationFailure;

/// `definition.Settings.Validate()`: the connection's own validator.
pub fn validate(p: &Provider) -> Vec<ValidationFailure> {
    NotificationDefinition::from_provider(p).validate_settings()
}

/// `_notificationFactory.Test(definition)`.
pub async fn test(notifier: &Notifier, p: &Provider, now: DateTime<Utc>) -> TestOutcome {
    notifier
        .test(&NotificationDefinition::from_provider(p), now)
        .await
}

/// `GrabTrigger`: an application's download, or Prowlarr's own search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrabTrigger {
    Api,
    Manual,
}

impl GrabTrigger {
    /// `source == "Prowlarr" ? Manual : Api`.
    pub fn of_source(source: &str) -> GrabTrigger {
        if source == "Prowlarr" {
            GrabTrigger::Manual
        } else {
            GrabTrigger::Api
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            GrabTrigger::Api => "Api",
            GrabTrigger::Manual => "Manual",
        }
    }
}

/// `IndexerDownloadEvent` as the notifications read it.
#[derive(Debug, Clone)]
pub struct GrabEvent {
    pub indexer_id: i64,
    pub indexer_tags: Vec<i64>,
    pub successful: bool,
    pub source: String,
    pub host: String,
    pub redirect: bool,
    pub trigger: GrabTrigger,
    /// The download client's name and kind, and the id it gave, for a grab
    /// sent to one.
    pub download_client: Option<String>,
    pub download_client_type: Option<String>,
    pub download_id: Option<String>,
    /// `ReleaseInfo`: what an application's download knows (a title, the
    /// indexer) or the whole release of a search.
    pub title: String,
    pub indexer: String,
    pub size: Option<i64>,
    /// By name; an indexer's own category has none.
    pub categories: Vec<Option<String>>,
    pub genres: Vec<String>,
    pub flags: Vec<String>,
    pub publish_date: Option<DateTime<Utc>>,
}

impl GrabEvent {
    /// `NotificationService.GetMessage`.
    pub fn message(&self) -> String {
        let mut message = match self.trigger {
            GrabTrigger::Manual => format!(
                "{} manually grabbed in Prowlarr from {}",
                self.title, self.indexer
            ),
            GrabTrigger::Api => format!("{} grabbed by {} from {}", self.title, self.source, self.indexer),
        };
        if let Some(client) = self.download_client.as_deref().filter(|c| !c.trim().is_empty()) {
            message.push_str(&format!(" and sent to {client}"));
        }
        message
    }
}

/// `Discord.OnGrab`: an embed with the fields the settings pick.
fn discord_payload(
    settings: &discord::Settings,
    grab: &GrabEvent,
    instance_name: &str,
    now: DateTime<Utc>,
) -> Value {
    let mut embed = Map::new();
    let author = if settings.author.trim().is_empty() {
        instance_name.to_string()
    } else {
        settings.author.clone()
    };
    embed.insert(
        "author".into(),
        json!({"name": author, "icon_url": discord::PROWLARR_ICON_URL}),
    );
    embed.insert("title".into(), json!("Release Grabbed"));
    embed.insert("description".into(), json!(grab.message()));
    embed.insert("timestamp".into(), json!(crate::notifications::timestamp(now)));
    embed.insert(
        "color".into(),
        json!(if grab.successful { 2605644 } else { 15749200 }),
    );
    let mut fields = Vec::new();
    for field in &settings.grab_fields {
        let (name, value) = match field {
            0 => ("Release", format!("```{}```", grab.title)),
            1 => ("Indexer", grab.indexer.clone()),
            2 => (
                "Download Client",
                grab.download_client.clone().unwrap_or_default(),
            ),
            3 => ("Grab Trigger", grab.trigger.as_str().to_string()),
            4 => ("Source", grab.source.clone()),
            5 => ("Host", grab.host.clone()),
            _ => continue,
        };
        if !value.trim().is_empty() {
            fields.push(json!({"name": name, "value": value, "inline": false}));
        }
    }
    embed.insert("fields".into(), Value::Array(fields));
    discord::payload(settings, None, Some(vec![Value::Object(embed)]))
}

/// `DateTime.MinValue`.
const MIN_DATE: &str = "0001-01-01T00:00:00Z";

/// `CustomScript.OnGrab`. An application's download knows a title and an
/// indexer: the rest is empty, its date `DateTime.MinValue`.
pub(crate) fn script_variables(grab: &GrabEvent, ctx: &Context<'_>) -> Variables {
    let names: Vec<&str> = grab
        .categories
        .iter()
        .map(|name| name.as_deref().unwrap_or(""))
        .collect();
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    let mut v = custom_script::event("Grab", ctx);
    v.set("Prowlarr_Release_Title", &grab.title)
        .set("Prowlarr_Release_Indexer", &grab.indexer)
        .set(
            "Prowlarr_Release_Size",
            grab.size.map(|size| size.to_string()).unwrap_or_default(),
        )
        .set("Prowlarr_Release_Genres", grab.genres.join("|"))
        .set("Prowlarr_Release_Categories", names.join("|"))
        .set("Prowlarr_Release_IndexerFlags", grab.flags.join("|"))
        .set(
            "Prowlarr_Release_PublishDate",
            grab.publish_date
                .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
                .unwrap_or_else(|| MIN_DATE.into()),
        )
        .set("Prowlarr_Download_Client", text(&grab.download_client))
        .set("Prowlarr_Download_Client_Type", text(&grab.download_client_type))
        .set("Prowlarr_Download_Id", text(&grab.download_id))
        .set("Prowlarr_Source", &grab.source)
        .set("Prowlarr_Host", &grab.host)
        .set("Prowlarr_Redirect", custom_script::boolean(grab.redirect));
    v
}

/// `WebhookBase.BuildGrabPayload`.
fn webhook_payload(grab: &GrabEvent, instance_name: &str, application_url: &str) -> Value {
    let mut release = Map::new();
    release.insert("releaseTitle".into(), json!(grab.title));
    release.insert("indexer".into(), json!(grab.indexer));
    if let Some(size) = grab.size {
        release.insert("size".into(), json!(size));
    }
    let categories: Vec<_> = grab.categories.iter().flatten().collect();
    release.insert("categories".into(), json!(categories));
    release.insert("genres".into(), json!(grab.genres));
    release.insert("indexerFlags".into(), json!(grab.flags));
    // `ReleaseInfo.PublishDate` is never null: an application's download
    // leaves it at `DateTime.MinValue`.
    release.insert(
        "publishDate".into(),
        json!(grab
            .publish_date
            .map(crate::time::format_utc)
            .unwrap_or_else(|| MIN_DATE.into())),
    );
    let mut o = Map::new();
    o.insert("eventType".into(), json!("Grab"));
    o.insert("instanceName".into(), json!(instance_name));
    o.insert("applicationUrl".into(), json!(application_url));
    o.insert("release".into(), Value::Object(release));
    o.insert("trigger".into(), json!(grab.trigger.as_str().to_lowercase()));
    o.insert("source".into(), json!(grab.source));
    o.insert("host".into(), json!(grab.host));
    for (key, value) in [
        ("downloadClient", &grab.download_client),
        ("downloadClientType", &grab.download_client_type),
        ("downloadId", &grab.download_id),
    ] {
        if let Some(v) = value {
            o.insert(key.into(), json!(v));
        }
    }
    Value::Object(o)
}

/// `ShouldHandleIndexer`: a connection with no tags hears of every
/// indexer, one with tags of those that share one.
fn handles_indexer(def: &NotificationDefinition, tags: &[i64]) -> bool {
    def.tags.is_empty() || def.tags.iter().any(|t| tags.contains(t))
}

impl Notifier {
    /// `NotificationService.Handle(IndexerDownloadEvent)`: each connection
    /// that asks for grabs, of the indexer's tags, the manual ones when it
    /// includes them.
    pub async fn on_prowlarr_grab(&self, grab: &GrabEvent, now: DateTime<Utc>) {
        let identity = self.identity();
        let (application_url, tags) = self.context_parts().await;
        for def in self.available(now, true).await {
            if !def.on_grab || !handles_indexer(&def, &grab.indexer_tags) {
                continue;
            }
            if grab.trigger == GrabTrigger::Manual && !def.include_manual_grabs {
                continue;
            }
            if def.is_script() {
                let ctx = Context {
                    identity: &identity,
                    application_url: &application_url,
                    tags: &tags,
                    now,
                };
                // The original's runs in the request that grabs, which is
                // answered once it ends.
                self.run_script_in_request(&def, "OnGrab", script_variables(grab, &ctx), now)
                    .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => {
                    let settings = discord::Settings::for_app(&def.settings, crate::Personality::Prowlarr);
                    let payload = discord_payload(&settings, grab, &identity.instance_name, now);
                    discord::send(self.http(), &settings, &payload)
                        .await
                        .map_err(discord::send_error_message)
                }
                Some(Kind::Webhook) => {
                    let settings = webhook::Settings::from_value(&def.settings);
                    let payload = webhook_payload(grab, &identity.instance_name, &application_url);
                    webhook::send(self.http(), &settings, &payload)
                        .await
                        .map_err(discord::send_error_message)
                }
                Some(Kind::Email) => {
                    email::send(self, &def.settings, "Release Grabbed", &grab.message()).await
                }
                Some(Kind::Telegram) => {
                    telegram::send(self, &def.settings, "Release Grabbed", &grab.message()).await
                }
                _ => Ok(()),
            };
            match result {
                Ok(()) => self.record_success(def.id).await,
                // Logged at Error, where the other events log a warning
                // (`NotificationService.Handle(IndexerDownloadEvent)`).
                Err(e) => {
                    self.record_failure(def.id, now).await;
                    tracing::error!(notification = %def.name, error = %e, "unable to send OnGrab notification");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grab(trigger: GrabTrigger, client: Option<&str>) -> GrabEvent {
        GrabEvent {
            indexer_id: 1,
            indexer_tags: vec![6],
            successful: true,
            source: "Sonarr".into(),
            host: "sonarr".into(),
            redirect: false,
            trigger,
            download_client: client.map(str::to_string),
            download_client_type: None,
            download_id: None,
            title: "Show.S01E01.1080p".into(),
            indexer: "NZBgeek".into(),
            size: Some(1024),
            categories: vec![Some("TV/HD".into()), None],
            genres: Vec::new(),
            flags: Vec::new(),
            publish_date: None,
        }
    }

    #[test]
    fn the_message_names_who_grabbed_and_where_it_went() {
        assert_eq!(
            grab(GrabTrigger::Api, None).message(),
            "Show.S01E01.1080p grabbed by Sonarr from NZBgeek"
        );
        assert_eq!(
            grab(GrabTrigger::Manual, Some("NZBGet")).message(),
            "Show.S01E01.1080p manually grabbed in Prowlarr from NZBgeek and sent to NZBGet"
        );
    }

    #[test]
    fn the_discord_embed_keeps_the_fields_with_a_value() {
        let settings =
            discord::Settings::from_value(&json!({"webHookUrl": "http://x", "grabFields": [0, 2, 3]}));
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-03T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let payload = discord_payload(&settings, &grab(GrabTrigger::Api, None), "Prowlarr", now);
        let fields = payload["embeds"][0]["fields"].as_array().unwrap();
        assert_eq!(
            fields
                .iter()
                .map(|f| f["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["Release", "Grab Trigger"]
        );
        assert_eq!(payload["embeds"][0]["author"]["name"], "Prowlarr");
        assert_eq!(payload["embeds"][0]["color"], 2605644);
    }

    #[test]
    fn the_webhook_carries_the_release_and_the_trigger() {
        let payload = webhook_payload(&grab(GrabTrigger::Manual, Some("NZBGet")), "Prowlarr", "");
        assert_eq!(payload["eventType"], "Grab");
        assert_eq!(payload["trigger"], "manual");
        assert_eq!(payload["release"]["categories"], json!(["TV/HD"]));
        assert_eq!(payload["downloadClient"], "NZBGet");
    }
}
