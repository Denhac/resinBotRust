//! Shared by the tests: reading testdata/, and turning the golden files' printers into ours.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, FixedOffset, TimeZone};
use serde_json::Value;

use crate::printers::{Link, Printer, Status};

pub fn testdata_path(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join(relative)
}

pub fn testdata_bytes(relative: &str) -> Vec<u8> {
    let path = testdata_path(relative);
    std::fs::read(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

pub fn testdata(relative: &str) -> String {
    String::from_utf8(testdata_bytes(relative)).unwrap()
}

/// The messages of a recorded session: the second column of each `seconds<TAB>message` line.
pub fn sdcp_messages(relative: &str) -> Vec<String> {
    testdata(relative)
        .lines()
        .map(|line| line.split_once('\t').unwrap().1.to_owned())
        .collect()
}

/// A golden file's `about` (with the fixed clock) and its `cases`.
pub fn golden(name: &str) -> (Value, Value) {
    let file: Value = serde_json::from_str(&testdata(&format!("golden/{name}"))).unwrap();
    (file["about"].clone(), file["cases"].clone())
}

/// The golden files' time zone: America/Denver, which is UTC-7 all through December.
pub fn zone() -> FixedOffset {
    FixedOffset::west_opt(7 * 3600).unwrap()
}

/// The golden files' fixed "now".
pub fn now(about: &Value) -> DateTime<FixedOffset> {
    zone()
        .timestamp_opt(about["now"].as_i64().unwrap(), 0)
        .unwrap()
}

/// A Python timestamp (float seconds) as a `SystemTime`.
pub fn at(seconds: f64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs_f64(seconds)
}

/// A printer as the Python server's /status showed it, as ours.
pub fn printer(ip: &str, view: &Value) -> Printer {
    let text = |key: &str| {
        view[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Printer {
        ip: ip.parse::<Ipv4Addr>().unwrap(),
        name: text("name"),
        machine_name: text("machine_name"),
        mainboard_id: text("mainboard_id"),
        // The Python treated only an explicit false as not connected.
        link: if view["connected"] == Value::Bool(false) {
            Link::Disconnected {
                last_status_at: view["status_time"].as_f64().map(at),
            }
        } else {
            Link::Connected
        },
        status: Status::from_message(&view["status"]),
    }
}

/// Waits up to 5 s for `condition`, checking every 20 ms.
pub async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "gave up waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
