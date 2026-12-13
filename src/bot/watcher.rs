//! Turns successive samples of the printers into the print transitions worth posting.
//!
//! A printer's first sample only records where it is, so a restart never announces a print
//! already underway. Completed and cancelled are posted only when a print was in progress,
//! and idle never posts on its own. Disconnected printers are skipped: their status is
//! stale, so their next live one is compared with the state from before the gap.

use std::collections::HashMap;
use std::net::Ipv4Addr;

use crate::printers::{Link, PrintInfo, Printer, Status};

/// What a printer is doing, as far as posts are concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    /// Machine work that isn't a print (file transfer, exposure test, self-check), and the
    /// file check before a print.
    Busy,
    Printing,
    Paused,
    Completed,
    Cancelled,
}

impl Phase {
    #[cfg(test)]
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Idle => "idle",
            Phase::Busy => "busy",
            Phase::Printing => "printing",
            Phase::Paused => "paused",
            Phase::Completed => "completed",
            Phase::Cancelled => "cancelled",
        }
    }
}

/// A transition worth a post.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Started,
    Paused,
    Resumed,
    Completed,
    Cancelled,
    Error,
}

impl EventKind {
    #[cfg(test)]
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Started => "started",
            EventKind::Paused => "paused",
            EventKind::Resumed => "resumed",
            EventKind::Completed => "completed",
            EventKind::Cancelled => "cancelled",
            EventKind::Error => "error",
        }
    }

    #[cfg(test)]
    pub fn parse(name: &str) -> Option<EventKind> {
        [
            EventKind::Started,
            EventKind::Paused,
            EventKind::Resumed,
            EventKind::Completed,
            EventKind::Cancelled,
            EventKind::Error,
        ]
        .into_iter()
        .find(|k| k.as_str() == name)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub kind: EventKind,
    pub ip: Ipv4Addr,
    pub name: String,
    pub info: PrintInfo,
}

// The print status codes that decide a print's phase. The v3.0.0 spec stops at 10, but
// Saturn firmware also sends codes the open-source clients disagree on: 10 is "file
// checking" (spec) or "stopping" (mslicer), 13 "canceled" or "printing", 16 "complete" or
// "preheating". Only codes every source agrees on are trusted here; anything else counts as
// printing, and the layer count settles how a print ended. 7 (stopping) isn't a cancel:
// Saturn 4 Ultra V1.5.2 sends it briefly on a normal finish (7 at 200/200 layers, then idle
// with 9).
const PAUSED: [i64; 2] = [5, 6]; // pausing, paused
const STOPPED: i64 = 8;
const COMPLETE: i64 = 9;
const FILE_CHECKING: i64 = 10;
const MACHINE_PRINTING: i64 = 1;

fn layers_done(info: &PrintInfo) -> bool {
    let total = info.total_layer.unwrap_or(0);
    total > 0 && info.current_layer.unwrap_or(0) >= total
}

/// The phase a status shows. `None` before any machine status has arrived, and when it has
/// no code that could be read: an empty list would otherwise read as idle, and mid-print
/// post a false "cancelled". (The Python read an empty list as idle.)
pub fn print_phase(status: &Status) -> Option<Phase> {
    let codes = status
        .current_status
        .as_ref()
        .filter(|codes| !codes.is_empty())?;
    // A list can pair printing with other work, such as a file upload mid-print.
    if !codes.contains(&MACHINE_PRINTING) {
        return Some(if codes.iter().all(|c| *c == 0) {
            Phase::Idle
        } else {
            Phase::Busy
        });
    }
    let empty = PrintInfo::default();
    let info = status.print_info.as_ref().unwrap_or(&empty);
    let stage = info.status;
    Some(match stage {
        Some(s) if PAUSED.contains(&s) => Phase::Paused,
        Some(COMPLETE) => Phase::Completed,
        _ if layers_done(info) => Phase::Completed,
        Some(STOPPED) => Phase::Cancelled,
        Some(FILE_CHECKING) => Phase::Busy,
        _ => Phase::Printing,
    })
}

/// What is remembered of one printer between samples.
struct Tracked {
    /// The print in progress: `Printing` or `Paused`, or `None`.
    active: Option<Phase>,
    error: i64,
}

#[derive(Default)]
pub struct Watcher {
    /// By mainboard ID, or address when the printer hasn't said its ID.
    printers: HashMap<String, Tracked>,
}

impl Watcher {
    /// Takes one sample of every printer, and returns its transitions.
    pub fn update(&mut self, printers: &[Printer]) -> Vec<Event> {
        let mut events = Vec::new();
        for printer in printers {
            if let Link::Disconnected { .. } = printer.link {
                continue;
            }
            let Some(status) = &printer.status else {
                continue;
            };
            let Some(phase) = print_phase(status) else {
                continue;
            };
            let info = status.print_info.clone().unwrap_or_default();
            let error = info.error_number.unwrap_or(0);
            let key = printer
                .mainboard_id
                .clone()
                .unwrap_or_else(|| printer.ip.to_string());
            let name = printer.display_name();

            let Some(tracked) = self.printers.get_mut(&key) else {
                // A busy printer could be mid-print or about to start one; wait for a phase
                // that says which before taking the baseline.
                if phase != Phase::Busy {
                    let active = matches!(phase, Phase::Printing | Phase::Paused).then_some(phase);
                    self.printers.insert(key, Tracked { active, error });
                }
                continue;
            };
            if let Some(kind) = transition(tracked, phase, &info) {
                events.push(Event {
                    kind,
                    ip: printer.ip,
                    name: name.clone(),
                    info: info.clone(),
                });
            }
            if error != 0 && error != tracked.error {
                events.push(Event {
                    kind: EventKind::Error,
                    ip: printer.ip,
                    name,
                    info,
                });
            }
            tracked.error = error;
        }
        events
    }
}

fn transition(tracked: &mut Tracked, phase: Phase, info: &PrintInfo) -> Option<EventKind> {
    let active = tracked.active;
    match phase {
        Phase::Printing | Phase::Paused => {
            tracked.active = Some(phase);
            match active {
                None => Some(EventKind::Started),
                Some(was) if was != phase => Some(if phase == Phase::Paused {
                    EventKind::Paused
                } else {
                    EventKind::Resumed
                }),
                Some(_) => None,
            }
        }
        Phase::Busy => None,
        Phase::Idle | Phase::Completed | Phase::Cancelled => {
            tracked.active = None;
            active?;
            Some(match phase {
                // The printer can drop straight to idle, skipping a completed state we'd
                // see; the leftover print info says how it ended.
                Phase::Idle if info.status == Some(COMPLETE) || layers_done(info) => {
                    EventKind::Completed
                }
                Phase::Idle | Phase::Cancelled => EventKind::Cancelled,
                _ => EventKind::Completed,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::bot::render::event_text;
    use crate::printers::Status;
    use crate::test_support::{golden, now, printer};

    #[test]
    fn phases_match_the_python() {
        for case in golden("phases.json").1.as_array().unwrap() {
            let phase = Status::from_message(&case["status"]).and_then(|s| print_phase(&s));
            let expected = match case["case"].as_str() {
                // A deliberate change: the Python read an empty list as idle.
                Some("empty_list") => None,
                _ => case["phase"].as_str(),
            };
            assert_eq!(phase.map(Phase::as_str), expected, "{}", case["case"]);
        }
    }

    #[test]
    fn transitions_match_the_python() {
        let (about, cases) = golden("watcher.json");
        for case in cases.as_array().unwrap() {
            let mut watcher = Watcher::default();
            for (n, step) in case["steps"].as_array().unwrap().iter().enumerate() {
                let sample: Vec<Printer> = step["statuses"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(ip, view)| printer(ip, view))
                    .collect();
                let ours: Vec<Value> = watcher
                    .update(&sample)
                    .iter()
                    .map(|e| {
                        serde_json::json!({
                            "event": e.kind.as_str(),
                            "ip": e.ip.to_string(),
                            "name": e.name,
                            "text": event_text(e.kind, &e.name, &e.info, &now(&about)),
                        })
                    })
                    .collect();
                assert_eq!(
                    Value::from(ours),
                    step["events"],
                    "{} step {n}",
                    case["case"]
                );
            }
        }
    }

    #[test]
    fn a_status_without_readable_codes_changes_nothing() {
        let status = |codes: Value| {
            Status::from_message(&serde_json::json!({"Status": {
                "CurrentStatus": codes,
                "PrintInfo": {"Status": 3, "CurrentLayer": 80, "TotalLayer": 200},
            }}))
            .unwrap()
        };
        let sample = |codes: Value| {
            let mut p = printer("192.0.2.11", &serde_json::json!({"name": "resin-left"}));
            p.status = Some(status(codes));
            vec![p]
        };
        assert_eq!(print_phase(&status(serde_json::json!([]))), None);
        assert_eq!(print_phase(&status(serde_json::json!(["x"]))), None);

        let mut watcher = Watcher::default();
        assert!(watcher.update(&sample(serde_json::json!([1]))).is_empty());
        for unreadable in [serde_json::json!([]), serde_json::json!(["x"])] {
            assert!(
                watcher.update(&sample(unreadable)).is_empty(),
                "no false cancel"
            );
        }
        assert!(
            watcher.update(&sample(serde_json::json!([1]))).is_empty(),
            "no false start"
        );
    }
}
