//! The bot: answering mentions and posting print transitions. It reaches the printers through
//! `Fleet` and Slack through `Chat`, so the tests can stand in for both.

pub mod commands;
pub mod mention;
pub mod render;
pub mod watcher;

use std::future::Future;
use std::net::Ipv4Addr;
use std::sync::LazyLock;
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone};
use regex::Regex;
use tokio::time::{MissedTickBehavior, interval};

use crate::printers::{CaptureError, Printer, Printers, Refresh, RefreshError, Screenshot};
use crate::slack::SlackError;
use watcher::{Event, EventKind, Watcher};

/// What the bot may ask of the printers.
pub trait Fleet: Clone + Send + Sync + 'static {
    /// Every known printer as it is now. Never waits on the network.
    fn printers(&self) -> Vec<Printer>;
    /// Discovery now; forgets printers that neither answer nor are connected.
    fn refresh(&self) -> impl Future<Output = Result<Refresh, RefreshError>> + Send;
    /// One frame from a printer's camera.
    fn screenshot(
        &self,
        ip: Ipv4Addr,
    ) -> impl Future<Output = Result<Screenshot, CaptureError>> + Send;
}

impl Fleet for Printers {
    fn printers(&self) -> Vec<Printer> {
        Printers::printers(self)
    }

    async fn refresh(&self) -> Result<Refresh, RefreshError> {
        Printers::refresh(self).await
    }

    async fn screenshot(&self, ip: Ipv4Addr) -> Result<Screenshot, CaptureError> {
        Printers::screenshot(self, ip).await
    }
}

/// What the bot may do in Slack.
pub trait Chat: Clone + Send + Sync + 'static {
    /// Posts `text` to `channel` (a name or an ID), in a thread when `thread_ts` is given.
    /// Returns the channel's ID.
    fn post(
        &self,
        channel: &str,
        text: &str,
        thread_ts: Option<&str>,
    ) -> impl Future<Output = Result<String, SlackError>> + Send;
    /// Uploads a picture with a comment, as one message.
    fn upload(&self, upload: Upload) -> impl Future<Output = Result<(), SlackError>> + Send;
}

/// A picture to share in a channel, which must be given by its ID.
#[derive(Clone, Debug, PartialEq)]
pub struct Upload {
    pub channel_id: String,
    pub thread_ts: Option<String>,
    pub jpeg: Vec<u8>,
    pub filename: String,
    pub title: String,
    pub comment: Option<String>,
}

/// The note under a snapshot that isn't intact.
fn smeared(damage: f64) -> String {
    format!(
        "\n_:warning: The camera's WiFi kept dropping packets, so no clean frame came through; \
         about {:.0}% of this one is smeared._",
        damage * 100.0
    )
}

/// A snapshot's file name: the printer's address, with underscores.
pub fn snapshot_name(ip: Ipv4Addr) -> String {
    format!("{}.jpg", ip.to_string().replace('.', "_"))
}

#[allow(clippy::expect_used)] // a constant pattern, compiled in the tests
static CHANNEL_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[CGD][A-Z0-9]{6,}$").expect("a valid pattern"));

/// Where print transitions go: NOTIFY_CHANNEL as configured, and its ID once known. Uploads
/// need the ID; a name's ID is learned from the answer to a post.
pub struct NotifyChannel {
    pub configured: String,
    pub id: Option<String>,
}

impl NotifyChannel {
    pub fn new(configured: String) -> NotifyChannel {
        let id = CHANNEL_ID.is_match(&configured).then(|| configured.clone());
        NotifyChannel { configured, id }
    }
}

/// How often the watcher samples the printers. Their status is cached, so this is cheap.
const SAMPLE_EVERY: Duration = Duration::from_secs(10);

/// Samples the printers forever and posts each print transition to `channel`. A completed
/// print's capture can take a minute; transitions meanwhile are caught by the next sample.
pub async fn watch<F: Fleet, C: Chat>(fleet: F, chat: C, channel: String) {
    let mut channel = NotifyChannel::new(channel);
    let mut watcher = Watcher::default();
    let mut tick = interval(SAMPLE_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        for event in watcher.update(&fleet.printers()) {
            if let Err(e) = post_event(&fleet, &chat, &mut channel, &event, &Local::now()).await {
                log::warn!("Failed to post to {}: {e}", channel.configured);
            }
        }
    }
}

/// The same, without Slack: each post goes to the log, and no snapshots are taken, so a
/// second bot never competes with the first for the cameras.
pub async fn watch_shadow<F: Fleet>(fleet: F, channel: String) {
    let mut watcher = Watcher::default();
    let mut tick = interval(SAMPLE_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        for event in watcher.update(&fleet.printers()) {
            let text = render::event_text(event.kind, &event.name, &event.info, &Local::now());
            let snapshot = if event.kind == EventKind::Completed {
                ", with a camera snapshot (not taken in shadow mode)"
            } else {
                ""
            };
            log::info!(
                "[shadow] would post to {channel}{snapshot}: {}",
                text.replace('\n', " | ")
            );
        }
    }
}

/// Posts one transition, with a camera frame when a print completed.
pub async fn post_event<F: Fleet, C: Chat, Tz: TimeZone>(
    fleet: &F,
    chat: &C,
    channel: &mut NotifyChannel,
    event: &Event,
    now: &DateTime<Tz>,
) -> Result<(), SlackError>
where
    Tz::Offset: std::fmt::Display,
{
    let mut text = render::event_text(event.kind, &event.name, &event.info, now);
    let mut jpeg = None;
    if event.kind == EventKind::Completed {
        match fleet.screenshot(event.ip).await {
            Ok(shot) => {
                if shot.damage > 0.0 {
                    text.push_str(&smeared(shot.damage));
                }
                jpeg = Some(shot.jpeg);
            }
            Err(e) => text.push_str(&format!(
                "\n_:camera_with_flash: Screenshot unavailable: {e}_"
            )),
        }
    }
    log::info!(
        "Posting to {}: {}",
        channel.configured,
        text.replace('\n', " | ")
    );

    let Some(jpeg) = jpeg else {
        channel.id = Some(chat.post(&channel.configured, &text, None).await?);
        return Ok(());
    };
    let (id, comment) = match &channel.id {
        Some(id) => (id.clone(), Some(text)),
        None => {
            // Nothing posted since the start, so the ID is still unknown: post the text to
            // learn it, and let the photo follow as its own message.
            let id = chat.post(&channel.configured, &text, None).await?;
            channel.id = Some(id.clone());
            (id, None)
        }
    };
    let upload = Upload {
        channel_id: id.clone(),
        thread_ts: None,
        jpeg,
        filename: snapshot_name(event.ip),
        title: event.name.clone(),
        comment: comment.clone(),
    };
    if let Err(e) = chat.upload(upload).await {
        log::warn!(
            "Failed to upload a screenshot to {}: {e}",
            channel.configured
        );
        if let Some(text) = comment {
            // The transition itself hasn't been posted yet.
            let text = format!("{text}\n_:camera_with_flash: Screenshot upload failed: {e}_");
            chat.post(&id, &text, None).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub mod fakes {
    //! Stand-ins for the printers and Slack, which write down what they are asked.

    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    use super::*;

    #[derive(Clone, Default)]
    pub struct FakeFleet {
        pub printers: Vec<Printer>,
        pub refresh: Option<Refresh>,
        pub refresh_fails: bool,
        /// By IP: a frame and its damage, or the error text.
        pub screenshots: HashMap<Ipv4Addr, Result<(Vec<u8>, f64), String>>,
    }

    impl Fleet for FakeFleet {
        fn printers(&self) -> Vec<Printer> {
            self.printers.clone()
        }

        async fn refresh(&self) -> Result<Refresh, RefreshError> {
            match (&self.refresh, self.refresh_fails) {
                (Some(refresh), false) => Ok(refresh.clone()),
                _ => Err(RefreshError::TimedOut),
            }
        }

        async fn screenshot(&self, ip: Ipv4Addr) -> Result<Screenshot, CaptureError> {
            match self.screenshots.get(&ip) {
                Some(Ok((jpeg, damage))) => Ok(Screenshot {
                    jpeg: jpeg.clone(),
                    damage: *damage,
                }),
                Some(Err(why)) => Err(CaptureError::Failed(why.clone())),
                None => Err(CaptureError::UnknownPrinter(ip)),
            }
        }
    }

    /// Writes each call down in the shape the Python goldens recorded them.
    #[derive(Clone, Default)]
    pub struct FakeChat {
        pub calls: Arc<Mutex<Vec<Value>>>,
        pub fail_uploads: bool,
    }

    impl Chat for FakeChat {
        async fn post(
            &self,
            channel: &str,
            text: &str,
            thread_ts: Option<&str>,
        ) -> Result<String, SlackError> {
            let mut call = json!({"call": "chat.postMessage", "channel": channel, "text": text});
            if let Some(ts) = thread_ts {
                call["thread_ts"] = ts.into();
            }
            self.calls.lock().unwrap().push(call);
            Ok("C0000000001".into())
        }

        async fn upload(&self, upload: Upload) -> Result<(), SlackError> {
            let mut call = json!({
                "call": "files.upload",
                "channel": upload.channel_id,
                "file": String::from_utf8(upload.jpeg).unwrap(),
                "filename": upload.filename,
                "title": upload.title,
                "initial_comment": upload.comment,
            });
            if let Some(ts) = upload.thread_ts {
                call["thread_ts"] = ts.into();
            }
            self.calls.lock().unwrap().push(call);
            if self.fail_uploads {
                return Err(SlackError::Refused("not_in_channel".into()));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::fakes::{FakeChat, FakeFleet};
    use super::*;
    use crate::printers::PrintInfo;
    use crate::test_support::{golden, now};

    #[test]
    fn knows_a_channel_id_as_the_python_did() {
        for case in golden("misc.json").1["is_channel_id"].as_array().unwrap() {
            let channel = case["channel"].as_str().unwrap();
            let id = NotifyChannel::new(channel.into()).id.is_some();
            assert_eq!(id, case["id"].as_bool().unwrap(), "{channel:?}");
        }
    }

    #[tokio::test]
    async fn posts_events_as_the_python_did() {
        let (about, cases) = golden("post_event.json");
        for case in cases.as_array().unwrap() {
            let ip: Ipv4Addr = "192.0.2.12".parse().unwrap();
            let shot = &case["screenshot"];
            let screenshot = match shot["jpeg"].as_str() {
                Some(jpeg) => Ok((jpeg.as_bytes().to_vec(), shot["damage"].as_f64().unwrap())),
                // A transition with no snapshot has neither.
                None => Err(shot["error"].as_str().unwrap_or("").to_owned()),
            };
            let fleet = FakeFleet {
                screenshots: [(ip, screenshot)].into(),
                ..FakeFleet::default()
            };
            let chat = FakeChat::default();
            let mut channel = NotifyChannel {
                configured: case["notify_channel"].as_str().unwrap().into(),
                id: case["channel_id"].as_str().map(str::to_owned),
            };
            let event = Event {
                kind: watcher::EventKind::parse(case["event"].as_str().unwrap()).unwrap(),
                ip,
                name: "resin-right".into(),
                info: PrintInfo::from_json(&case["info"]),
            };
            post_event(&fleet, &chat, &mut channel, &event, &now(&about))
                .await
                .unwrap();
            let calls = chat.calls.lock().unwrap().clone();
            assert_eq!(Value::from(calls), case["calls"], "{}", case["case"]);
            assert_eq!(
                channel.id.as_deref(),
                case["returned"].as_str(),
                "{}",
                case["case"]
            );
        }
    }

    #[tokio::test]
    async fn a_failed_upload_still_posts_the_transition() {
        let ip: Ipv4Addr = "192.0.2.12".parse().unwrap();
        let fleet = FakeFleet {
            screenshots: [(ip, Ok((b"jpeg".to_vec(), 0.0)))].into(),
            ..FakeFleet::default()
        };
        let chat = FakeChat {
            fail_uploads: true,
            ..FakeChat::default()
        };
        let mut channel = NotifyChannel::new("C0000000009".into());
        let event = Event {
            kind: EventKind::Completed,
            ip,
            name: "resin-right".into(),
            info: PrintInfo::default(),
        };
        let (about, _) = golden("post_event.json");
        post_event(&fleet, &chat, &mut channel, &event, &now(&about))
            .await
            .unwrap();
        let calls = chat.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "the upload, then the text alone: {calls:?}");
        assert_eq!(calls[1]["channel"], "C0000000009");
        assert!(calls[1]["text"].as_str().unwrap().ends_with(
            "_:camera_with_flash: Screenshot upload failed: Slack refused it: not_in_channel_"
        ));
    }
}
