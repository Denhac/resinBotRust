//! The Slack part. So far, the watcher and every text; until the Slack client exists
//! (phase 2), the posts go to the log, which is shadow mode.

pub mod render;
pub mod watcher;

use std::time::Duration;

use chrono::Local;
use tokio::time::{MissedTickBehavior, interval};

use crate::printers::Printers;
use watcher::{EventKind, Watcher};

/// How often the watcher samples the printers. Their status is cached, so this is cheap.
const SAMPLE_EVERY: Duration = Duration::from_secs(10);

/// Samples the printers forever and logs each print transition as the post it would make
/// to `channel`. Shadow mode takes no camera snapshots.
pub async fn watch_shadow(printers: Printers, channel: String) {
    let mut watcher = Watcher::default();
    let mut tick = interval(SAMPLE_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        for event in watcher.update(&printers.printers()) {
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
