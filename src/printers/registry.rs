//! The known printers, and what the rest of the program may ask of them (`Printers`).
//!
//! Each known printer has one connection task (connection.rs), owned by its entry here:
//! forgetting a printer drops its entry, and with it the task. The registry's lock is a
//! plain mutex that is never held across an `.await`.

use std::io;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use tokio::sync::Notify;
use tokio::time::timeout;

use super::capture::{self, CaptureError, Screenshot};
use super::connection;
use super::discovery;
use super::sdcp::{Identity, Message};
use super::{Link, Printer, Refresh, RefreshState, Settings};
use crate::supervise::AbortOnDrop;

/// How long `refresh` may take in all, waiting out a pass already running included.
const REFRESH_LIMIT: Duration = Duration::from_secs(60);
/// How long a screenshot waits for another to finish before it gives up.
const CAPTURE_QUEUE_LIMIT: Duration = Duration::from_secs(60);

/// The printers: a cheap handle, shared by every task that needs them.
#[derive(Clone)]
pub struct Printers {
    shared: Arc<Shared>,
}

/// Why `refresh` failed.
#[derive(Debug)]
pub enum RefreshError {
    TimedOut,
    Failed(io::Error),
}

impl std::fmt::Display for RefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RefreshError::TimedOut => f.write_str("Printer discovery timed out."),
            RefreshError::Failed(e) => write!(f, "Printer discovery failed: {e}"),
        }
    }
}

impl std::error::Error for RefreshError {}

pub(super) struct Shared {
    pub(super) settings: Settings,
    known: Mutex<Vec<Entry>>,
    /// Discovery passes run one at a time.
    discovery: tokio::sync::Mutex<()>,
    /// Captures run one at a time.
    capture: Arc<tokio::sync::Mutex<()>>,
    next_id: AtomicU64,
}

struct Entry {
    /// Tells this entry from a later one at the same address.
    id: u64,
    ip: Ipv4Addr,
    identity: Identity,
    connected: bool,
    status: Option<super::Status>,
    status_at: Option<SystemTime>,
    retry: Arc<Notify>,
    task: Option<AbortOnDrop<()>>,
}

impl Entry {
    fn new(id: u64, ip: Ipv4Addr, identity: Identity) -> Entry {
        Entry {
            id,
            ip,
            identity,
            connected: false,
            status: None,
            status_at: None,
            retry: Arc::new(Notify::new()),
            task: None,
        }
    }

    fn printer(&self) -> Printer {
        Printer {
            ip: self.ip,
            name: self.identity.name.clone(),
            machine_name: self.identity.machine_name.clone(),
            mainboard_id: self.identity.mainboard_id.clone(),
            link: if self.connected {
                Link::Connected
            } else {
                Link::Disconnected {
                    last_status_at: self.status_at,
                }
            },
            status: self.status.clone(),
        }
    }

    fn task_alive(&self) -> bool {
        self.task.as_ref().is_some_and(|task| !task.is_finished())
    }

    /// Takes the names a reply carries, keeping known ones the reply lacks.
    fn learn(&mut self, identity: Identity) {
        if identity.mainboard_id.is_some() {
            self.identity.mainboard_id = identity.mainboard_id;
        }
        if identity.name.is_some() {
            self.identity.name = identity.name;
        }
        if identity.machine_name.is_some() {
            self.identity.machine_name = identity.machine_name;
        }
    }
}

impl Printers {
    pub fn new(settings: Settings) -> Printers {
        Printers {
            shared: Arc::new(Shared {
                settings,
                known: Mutex::new(Vec::new()),
                discovery: tokio::sync::Mutex::new(()),
                capture: Arc::new(tokio::sync::Mutex::new(())),
                next_id: AtomicU64::new(1),
            }),
        }
    }

    /// Every known printer as it is now, in the order they were found. Never waits on the
    /// network.
    pub fn printers(&self) -> Vec<Printer> {
        self.shared.lock().iter().map(Entry::printer).collect()
    }

    /// Runs discovery now, waiting out a pass already running. Printers that neither answer
    /// nor are connected are forgotten.
    #[expect(dead_code, reason = "the Slack replies use it in phase 2")]
    pub async fn refresh(&self) -> Result<Refresh, RefreshError> {
        match timeout(REFRESH_LIMIT, self.discover_and_apply(true)).await {
            Ok(result) => result.map_err(RefreshError::Failed),
            Err(_) => Err(RefreshError::TimedOut),
        }
    }

    /// Runs discovery at once, then every few minutes, for as long as the program runs.
    /// These passes never forget a printer: one that is switched off stays listed as not
    /// connected, and its connection keeps retrying.
    pub async fn discover_forever(self) {
        loop {
            if let Err(e) = self.discover_and_apply(false).await {
                log::warn!("Discovery failed: {e}");
            }
            let settings = &self.shared.settings;
            let wait = if self.shared.lock().is_empty() {
                settings.discovery_every_while_none
            } else {
                settings.discovery_every
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// One frame from a printer's camera, taken by a task of its own: it finishes, and
    /// switches the camera's stream off again, even if the caller stops waiting.
    #[expect(dead_code, reason = "the Slack replies use it in phase 2")]
    pub async fn screenshot(&self, ip: Ipv4Addr) -> Result<Screenshot, CaptureError> {
        let mainboard_id = self
            .shared
            .lock()
            .iter()
            .find(|entry| entry.ip == ip)
            .map(|entry| entry.identity.mainboard_id.clone())
            .ok_or(CaptureError::UnknownPrinter(ip))?;
        let turn = timeout(
            CAPTURE_QUEUE_LIMIT,
            Arc::clone(&self.shared.capture).lock_owned(),
        )
        .await
        .map_err(|_| CaptureError::Busy)?;
        let settings = self.shared.settings.clone();
        let task = tokio::spawn(async move {
            let _turn = turn;
            capture::capture(&settings, ip, mainboard_id.as_deref()).await
        });
        task.await
            .unwrap_or_else(|e| Err(CaptureError::Crashed(e.to_string())))
    }

    /// Waits up to `limit` for a capture in progress to finish, so its camera stream is
    /// switched off before the program exits.
    pub async fn wait_for_capture(&self, limit: Duration) {
        let _ = timeout(limit, self.shared.capture.lock()).await;
    }

    async fn discover_and_apply(&self, drop_missing: bool) -> io::Result<Refresh> {
        let _pass = self.shared.discovery.lock().await;
        let settings = &self.shared.settings;
        let found =
            discovery::discover(settings.discovery_target, settings.discovery_quiet).await?;
        Ok(self.apply(found, drop_missing))
    }

    /// Reconciles the known printers with a discovery pass's replies, and starts the
    /// connections that need starting.
    pub(super) fn apply(&self, found: Vec<(Ipv4Addr, Identity)>, drop_missing: bool) -> Refresh {
        let mut known = self.shared.lock();
        let (refresh, to_start) = reconcile(&mut known, found, drop_missing, || {
            self.shared.next_id.fetch_add(1, Ordering::Relaxed)
        });
        for entry in known.iter_mut().filter(|e| to_start.contains(&e.ip)) {
            let task = connection::keep_connected(
                Arc::clone(&self.shared),
                entry.ip,
                entry.id,
                Arc::clone(&entry.retry),
            );
            entry.task = Some(AbortOnDrop::new(tokio::spawn(task)));
        }
        refresh
    }
}

/// What a connection task may do to its own printer's entry. Each returns `None` (or
/// `false`) once the entry is gone or belongs to a newer printer at the same address.
impl Shared {
    fn lock(&self) -> MutexGuard<'_, Vec<Entry>> {
        // A panic elsewhere while holding the lock leaves plain data behind; carry on.
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn with_entry<R>(&self, ip: Ipv4Addr, id: u64, f: impl FnOnce(&mut Entry) -> R) -> Option<R> {
        self.lock()
            .iter_mut()
            .find(|entry| entry.ip == ip && entry.id == id)
            .map(f)
    }

    pub(super) fn is_current(&self, ip: Ipv4Addr, id: u64) -> bool {
        self.with_entry(ip, id, |_| ()).is_some()
    }

    pub(super) fn mainboard_id(&self, ip: Ipv4Addr, id: u64) -> Option<Option<String>> {
        self.with_entry(ip, id, |entry| entry.identity.mainboard_id.clone())
    }

    pub(super) fn set_connected(&self, ip: Ipv4Addr, id: u64, connected: bool) -> bool {
        self.with_entry(ip, id, |entry| entry.connected = connected)
            .is_some()
    }

    /// Stores what a message says about the printer.
    pub(super) fn record(&self, ip: Ipv4Addr, id: u64, message: Message) -> bool {
        self.with_entry(ip, id, |entry| match message {
            Message::Status {
                status,
                mainboard_id,
            } => {
                entry.status = status;
                entry.status_at = Some(SystemTime::now());
                if mainboard_id.is_some() {
                    entry.identity.mainboard_id = mainboard_id;
                }
            }
            Message::Attributes(identity) => entry.learn(identity),
            Message::Other => {}
        })
        .is_some()
    }
}

/// The Python's `refresh_printers`, rule for rule:
/// - the same mainboard answering from a new address replaces its old entry
/// - a new address is added; a known one takes the names its reply carries
/// - a known printer that answered while not connected is retried at once
/// - one that didn't answer is kept while connected, or when `drop_missing` is false, and
///   otherwise forgotten
///
/// Returns the report and the addresses whose connection task must be started.
fn reconcile(
    known: &mut Vec<Entry>,
    found: Vec<(Ipv4Addr, Identity)>,
    drop_missing: bool,
    mut next_id: impl FnMut() -> u64,
) -> (Refresh, Vec<Ipv4Addr>) {
    let answered: Vec<Ipv4Addr> = found.iter().map(|(ip, _)| *ip).collect();
    let mut kept: Vec<(Printer, RefreshState)> = Vec::new();
    let mut removed: Vec<Printer> = Vec::new();
    let mut to_start = Vec::new();

    for (ip, identity) in found {
        if let Some(mainboard_id) = &identity.mainboard_id {
            let moved = |entry: &Entry| {
                entry.ip != ip
                    && !answered.contains(&entry.ip)
                    && entry.identity.mainboard_id.as_ref() == Some(mainboard_id)
            };
            for old in known.iter().filter(|e| moved(e)) {
                log::info!("Printer {mainboard_id} moved from {} to {ip}", old.ip);
                removed.push(old.printer());
            }
            known.retain(|e| !moved(e));
        }

        let state = match known.iter_mut().find(|e| e.ip == ip) {
            None => {
                log::info!(
                    "Found printer {} at {ip}",
                    identity.name.as_deref().unwrap_or("(unnamed)")
                );
                known.push(Entry::new(next_id(), ip, identity));
                RefreshState::New
            }
            Some(entry) => {
                entry.learn(identity);
                if entry.connected {
                    RefreshState::Active
                } else {
                    RefreshState::Reconnected
                }
            }
        };
        if let Some(entry) = known.iter().find(|e| e.ip == ip) {
            if !entry.task_alive() {
                to_start.push(ip);
            } else if state == RefreshState::Reconnected {
                log::info!("Reconnecting to printer at {ip}");
                entry.retry.notify_one();
            }
            kept.push((entry.printer(), state));
        }
    }

    let mut forget = Vec::new();
    for entry in known.iter() {
        if answered.contains(&entry.ip) || kept.iter().any(|(p, _)| p.ip == entry.ip) {
            continue;
        }
        if entry.connected || !drop_missing {
            kept.push((entry.printer(), RefreshState::NoReply));
        } else {
            log::info!(
                "Dropped printer at {}: no discovery reply and no connection",
                entry.ip
            );
            removed.push(entry.printer());
            forget.push(entry.ip);
        }
    }
    known.retain(|e| !forget.contains(&e.ip));

    (Refresh { kept, removed }, to_start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::golden;
    use serde_json::Value;

    fn identity(v: &Value) -> Identity {
        let text = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        Identity {
            mainboard_id: text("mainboard_id"),
            name: text("name"),
            machine_name: text("machine_name"),
        }
    }

    fn view(printer: &Printer, state: Option<RefreshState>) -> Value {
        let mut v = serde_json::json!({
            "name": printer.name,
            "machine_name": printer.machine_name,
            "mainboard_id": printer.mainboard_id,
            "connected": printer.link == Link::Connected,
            "status_time": null,
        });
        if let Some(state) = state {
            v["state"] = state.as_str().into();
        }
        v
    }

    #[test]
    fn reconciles_as_the_python_did() {
        let (_, cases) = golden("reconcile.json");
        for case in cases.as_array().unwrap() {
            let name = case["case"].as_str().unwrap();
            let mut id = 0;
            let mut known: Vec<Entry> = case["known"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(ip, v)| {
                    id += 1;
                    let mut entry = Entry::new(id, ip.parse().unwrap(), identity(v));
                    entry.connected = v["connected"].as_bool().unwrap();
                    entry
                })
                .collect();
            let found = case["replies"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(ip, v)| (ip.parse().unwrap(), identity(v)))
                .collect();
            let drop_missing = case["drop_missing"].as_bool().unwrap();
            let (refresh, _) = reconcile(&mut known, found, drop_missing, || {
                id += 1;
                id
            });

            let kept: serde_json::Map<String, Value> = refresh
                .kept
                .iter()
                .map(|(p, s)| (p.ip.to_string(), view(p, Some(*s))))
                .collect();
            let removed: serde_json::Map<String, Value> = refresh
                .removed
                .iter()
                .map(|p| (p.ip.to_string(), view(p, None)))
                .collect();
            // Value's equality ignores key order, and the order is what the reply lists.
            let order = |m: &serde_json::Map<String, Value>| m.keys().cloned().collect::<Vec<_>>();
            assert_eq!(
                order(&kept),
                order(case["result"]["printers"].as_object().unwrap()),
                "{name}: order"
            );
            assert_eq!(
                Value::Object(kept),
                case["result"]["printers"],
                "{name}: kept"
            );
            assert_eq!(
                Value::Object(removed),
                case["result"]["removed"],
                "{name}: removed"
            );
            let mut after: Vec<String> = known.iter().map(|e| e.ip.to_string()).collect();
            after.sort();
            assert_eq!(
                serde_json::json!(after),
                case["after"],
                "{name}: known after"
            );
        }
    }
}
