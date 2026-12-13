//! Every text the bot posts, word for word as the Python wrote it. The tests compare each
//! with the Python's own output, in testdata/golden/.

use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, TimeDelta, TimeZone};

use super::watcher::EventKind;
use crate::printers::{Link, PrintInfo, Printer, Refresh, RefreshState};

/// SDCP v3.0.0's machine status codes.
fn machine_status(code: i64) -> String {
    match code {
        0 => "Idle".into(),
        1 => "Printing".into(),
        2 => "Transferring file".into(),
        3 => "Exposure test".into(),
        4 => "Self-check".into(),
        _ => format!("Unknown ({code})"),
    }
}

/// SDCP v3.0.0's print status codes.
fn print_status(code: i64) -> String {
    let name = match code {
        0 => "Idle",
        1 => "Homing",
        2 => "Descending",
        3 => "Exposing",
        4 => "Lifting",
        5 => "Pausing",
        6 => "Paused",
        7 => "Stopping",
        8 => "Stopped",
        9 => "Complete",
        10 => "File checking",
        _ => return format!("Unknown ({code})"),
    };
    name.into()
}

/// SDCP v3.0.0's print error codes.
fn print_error(code: Option<i64>) -> String {
    let name = match code {
        Some(1) => "File MD5 check failed",
        Some(2) => "File read failed",
        Some(3) => "Resolution mismatch",
        Some(4) => "Format mismatch",
        Some(5) => "Machine model mismatch",
        Some(other) => return format!("code {other}"),
        None => return "code None".into(),
    };
    name.into()
}

/// A millisecond count as "2h 5m" or "5m".
pub fn format_duration(ms: Option<i64>) -> Option<String> {
    let minutes = ms?.max(0) / 1000 / 60;
    let (hours, minutes) = (minutes / 60, minutes % 60);
    Some(if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    })
}

/// Layer progress as "80/200 layers (40.0%)".
pub fn format_progress(info: &PrintInfo) -> Option<String> {
    let (current, total) = (info.current_layer?, info.total_layer?);
    if total == 0 {
        return None;
    }
    let percent = current as f64 / total as f64 * 100.0;
    Some(format!("{current}/{total} layers ({percent:.1}%)"))
}

/// The time `ms` from `now`, as a Slack date each reader sees in their own time zone. The
/// text after `|` is for clients that can't show it, in the Pi's zone. `None` when that time
/// is past what a date can hold, as with a nonsense estimate from a printer.
pub fn format_eta<Tz: TimeZone>(ms: i64, now: &DateTime<Tz>) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    let eta = now
        .clone()
        .checked_add_signed(TimeDelta::try_milliseconds(ms)?)?;
    let (token, fallback) = if eta.date_naive() == now.date_naive() {
        ("{time}", eta.format("%-I:%M %p").to_string())
    } else {
        (
            "{date_short_pretty} at {time}",
            eta.format("%b %-d at %-I:%M %p").to_string(),
        )
    };
    Some(format!("<!date^{}^{token}|{fallback}>", eta.timestamp()))
}

/// A moment as a Slack date each reader sees in their own time zone.
pub fn format_slack_time<Tz: TimeZone>(at: Option<SystemTime>, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let seconds = at
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .filter(|s| *s > 0)
        .and_then(|s| i64::try_from(s).ok());
    let Some(local) = seconds.and_then(|s| zone.timestamp_opt(s, 0).single()) else {
        return "an unknown time".into();
    };
    format!(
        "<!date^{}^{{date_short_pretty}} at {{time}}|{}>",
        local.timestamp(),
        local.format("%Y-%m-%d %H:%M")
    )
}

/// "name (model @ ip)", with whatever of that is known.
pub fn printer_label(printer: &Printer) -> String {
    let ip = printer.ip;
    match (&printer.name, &printer.machine_name) {
        (Some(name), Some(machine)) => format!("{name} ({machine} @ {ip})"),
        (Some(name), None) => format!("{name} ({ip})"),
        (None, Some(machine)) => format!("{machine} ({ip})"),
        (None, None) => ip.to_string(),
    }
}

/// One printer's status, as the reply to a mention shows it.
pub fn printer_text<Tz: TimeZone>(printer: &Printer, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let label = printer_label(printer);
    let Some(status) = &printer.status else {
        return match printer.link {
            Link::Disconnected { .. } => {
                format!("*{label}*\n_:warning: Not connected, and no data received yet._")
            }
            Link::Connected => format!("*{label}*\n_No data received yet._"),
        };
    };
    let machine = match &status.current_status {
        Some(codes) if !codes.is_empty() => codes
            .iter()
            .map(|c| machine_status(*c))
            .collect::<Vec<_>>()
            .join(", "),
        _ => "Unknown".into(),
    };
    let mut lines = vec![format!("*{label}*"), format!("*Status:* {machine}")];

    if let Some(info) = &status.print_info {
        if let Some(stage) = info.status {
            lines.push(format!("*Stage:* {}", print_status(stage)));
        }
        if let Some(file) = &info.filename {
            lines.push(format!("*File:* {file}"));
        }
        if let Some(progress) = format_progress(info) {
            lines.push(format!("*Progress:* {progress}"));
        }
        // No remaining-time field; it comes from the tick counters (milliseconds).
        if let (Some(current), Some(total)) = (info.current_ticks, info.total_ticks)
            && total != 0
            && let Some(left) = format_duration(Some(total.saturating_sub(current)))
        {
            lines.push(format!("*Time remaining:* ~{left}"));
        }
        if let Some(error) = info.error_number.filter(|e| *e != 0) {
            lines.push(format!(":warning: *Error:* {}", print_error(Some(error))));
        }
    }
    if let Some(temperature) = status.uv_led_temp {
        lines.push(format!("*UV LED temp:* {temperature:.1}°C"));
    }
    if let Link::Disconnected { last_status_at } = printer.link {
        lines.push(format!(
            "_:warning: No live connection to this printer; this is its last status, from {}._",
            format_slack_time(last_status_at, zone)
        ));
    }
    lines.join("\n")
}

/// The reply to `refresh`.
pub fn refresh_text(refresh: &Refresh) -> String {
    let mut lines = if refresh.kept.is_empty() {
        vec![":resin-printer: Discovery found no printers.".to_owned()]
    } else {
        let mut lines = vec![format!(
            ":resin-printer: Discovery done — tracking {} printer(s):",
            refresh.kept.len()
        )];
        for (printer, state) in &refresh.kept {
            let note = match state {
                RefreshState::New => Some("newly found"),
                RefreshState::Reconnected => Some("reconnecting"),
                RefreshState::NoReply => Some("didn't answer, but its connection is still up"),
                RefreshState::Active => None,
            };
            let note = note.map(|n| format!(" — _{n}_")).unwrap_or_default();
            lines.push(format!("• {}{note}", printer_label(printer)));
        }
        lines
    };
    if !refresh.removed.is_empty() {
        let gone: Vec<String> = refresh.removed.iter().map(printer_label).collect();
        lines.push(format!(
            "_Dropped {} printer(s) that stopped responding: {}_",
            refresh.removed.len(),
            gone.join(", ")
        ));
    }
    lines.join("\n")
}

/// A transition's post: a headline, then labelled lines like the status reply.
pub fn event_text<Tz: TimeZone>(
    kind: EventKind,
    name: &str,
    info: &PrintInfo,
    now: &DateTime<Tz>,
) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let (emoji, what) = match kind {
        EventKind::Started => (":resin-printer:", "started a print".to_owned()),
        EventKind::Paused => (":double_vertical_bar:", "paused".to_owned()),
        EventKind::Resumed => (":arrow_forward:", "resumed".to_owned()),
        EventKind::Completed => (":white_check_mark:", "finished a print".to_owned()),
        EventKind::Cancelled => (":octagonal_sign:", "cancelled".to_owned()),
        EventKind::Error => (
            ":warning:",
            format!("error: {}", print_error(info.error_number)),
        ),
    };
    let mut lines = vec![format!("{emoji} *{name}* {what}")];
    if let Some(file) = &info.filename {
        lines.push(format!("*File:* {file}"));
    }
    match kind {
        EventKind::Started => {
            if let Some(total) = info.total_layer.filter(|t| *t != 0) {
                lines.push(format!("*Layers:* {total}"));
            }
            let remaining = match (info.total_ticks, info.current_ticks) {
                (Some(total), Some(current)) => total.saturating_sub(current),
                _ => 0,
            };
            if remaining > 0
                && let Some(estimate) = format_duration(Some(remaining))
                && let Some(eta) = format_eta(remaining, now)
            {
                lines.push(format!("*Estimated time:* ~{estimate} (done around {eta})"));
            }
        }
        EventKind::Completed => {
            if let (Some(current), Some(total)) = (info.current_layer, info.total_layer)
                && total != 0
            {
                lines.push(format!("*Layers:* {current}/{total}"));
            }
            if let Some(took) = format_duration(info.current_ticks) {
                // TotalTicks is the slicer's estimate, which the real time can overrun.
                let note = match format_duration(info.total_ticks) {
                    Some(estimate) if estimate != took => format!(" (estimated ~{estimate})"),
                    _ => String::new(),
                };
                lines.push(format!("*Print time:* ~{took}{note}"));
            }
        }
        _ => {
            if let Some(progress) = format_progress(info) {
                let elapsed = format_duration(info.current_ticks)
                    .map(|e| format!(", ~{e} in"))
                    .unwrap_or_default();
                lines.push(format!("*Progress:* {progress}{elapsed}"));
            }
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::printers::sdcp;
    use crate::test_support::{at, golden, now, printer, zone};

    fn cases(name: &str) -> Vec<Value> {
        golden(name).1.as_array().unwrap().clone()
    }

    #[test]
    fn printer_texts_match_the_python() {
        for case in cases("render.json") {
            let p = printer(case["ip"].as_str().unwrap(), &case["printer"]);
            assert_eq!(
                printer_text(&p, &zone()),
                case["text"].as_str().unwrap(),
                "{}",
                case["case"]
            );
        }
    }

    #[test]
    fn event_texts_match_the_python() {
        let (about, _) = golden("events.json");
        for case in cases("events.json") {
            let kind = EventKind::parse(case["event"].as_str().unwrap()).unwrap();
            let info = PrintInfo::from_json(&case["info"]);
            let text = event_text(kind, case["name"].as_str().unwrap(), &info, &now(&about));
            assert_eq!(text, case["text"].as_str().unwrap(), "{}", case["case"]);
        }
    }

    #[test]
    fn refresh_texts_match_the_python() {
        for case in cases("refresh_text.json") {
            let views = |key: &str| -> Vec<(Printer, Value)> {
                case["result"][key]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(ip, v)| (printer(ip, v), v.clone()))
                    .collect()
            };
            let refresh = Refresh {
                kept: views("printers")
                    .into_iter()
                    .map(|(p, v)| {
                        let state = match v["state"].as_str().unwrap() {
                            "new" => RefreshState::New,
                            "reconnected" => RefreshState::Reconnected,
                            "active" => RefreshState::Active,
                            _ => RefreshState::NoReply,
                        };
                        (p, state)
                    })
                    .collect(),
                removed: views("removed").into_iter().map(|(p, _)| p).collect(),
            };
            assert_eq!(
                refresh_text(&refresh),
                case["text"].as_str().unwrap(),
                "{}",
                case["case"]
            );
        }
    }

    #[test]
    fn small_formatters_match_the_python() {
        let (about, misc) = golden("misc.json");
        for case in misc["format_duration"].as_array().unwrap() {
            let ms = sdcp::int(Some(&case["ms"]));
            assert_eq!(
                format_duration(ms).as_deref(),
                case["text"].as_str(),
                "{}",
                case["ms"]
            );
        }
        for case in misc["format_progress"].as_array().unwrap() {
            let info = PrintInfo::from_json(&case["info"]);
            assert_eq!(
                format_progress(&info).as_deref(),
                case["text"].as_str(),
                "{}",
                case["info"]
            );
        }
        for case in misc["format_eta"].as_array().unwrap() {
            let text = format_eta(case["ms"].as_i64().unwrap(), &now(&about));
            assert_eq!(text.as_deref(), case["text"].as_str(), "{}", case["ms"]);
        }
        for case in misc["format_slack_time"].as_array().unwrap() {
            let text = format_slack_time(case["ts"].as_f64().map(at), &zone());
            assert_eq!(text, case["text"].as_str().unwrap(), "{}", case["ts"]);
        }
    }

    #[test]
    fn a_nonsense_estimate_leaves_out_the_estimate() {
        // -1 as a u64 reads as i64::MAX ms: hundreds of millions of years, past chrono's
        // last date. The Python's post failed on it (an OverflowError).
        let info = PrintInfo::from_json(&serde_json::json!({
            "Status": 1, "Filename": "part.goo", "CurrentLayer": 0, "TotalLayer": 200,
            "CurrentTicks": 0, "TotalTicks": 18_446_744_073_709_551_615_u64,
        }));
        assert_eq!(info.total_ticks, Some(i64::MAX));
        let now = zone().timestamp_opt(1_797_000_000, 0).unwrap();
        assert_eq!(format_eta(i64::MAX, &now), None);
        assert_eq!(
            event_text(EventKind::Started, "resin-left", &info, &now),
            ":resin-printer: *resin-left* started a print\n*File:* part.goo\n*Layers:* 200"
        );
    }
}
