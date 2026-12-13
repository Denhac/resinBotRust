//! Answering a mention: help, a refresh, or the status (and snapshots) of some printers, in
//! the mention's thread.

use chrono::TimeZone;

use super::commands::{self, Command};
use super::render;
use super::{Chat, Fleet, Upload, smeared, snapshot_name};
use crate::printers::Printer;
use crate::slack::SlackError;

/// A mention of the bot, as Slack sent it.
#[derive(Clone, Debug, PartialEq)]
pub struct Mention {
    pub channel: String,
    pub ts: String,
    /// Set when the mention was itself in a thread.
    pub thread_ts: Option<String>,
    pub text: String,
}

/// Answers one mention. A reply that can't be posted ends the answer, as in the Python.
pub async fn answer<F: Fleet, C: Chat, Tz: TimeZone>(
    fleet: &F,
    chat: &C,
    mention: &Mention,
    zone: &Tz,
) -> Result<(), SlackError>
where
    Tz::Offset: std::fmt::Display,
{
    let channel = mention.channel.as_str();
    // Reply in the mention's thread, or start one on the mention.
    let thread = mention.thread_ts.as_deref().unwrap_or(&mention.ts);
    let say = async |text: String| chat.post(channel, &text, Some(thread)).await;
    let Command {
        help,
        refresh,
        screenshot,
        filters,
    } = commands::parse(&mention.text);

    if help {
        say(commands::help_text()).await?;
        return Ok(());
    }
    if refresh {
        say(":mag: Scanning the network for printers…".into()).await?;
        let reply = match fleet.refresh().await {
            Ok(found) => render::refresh_text(&found),
            Err(e) => format!(":warning: {e}"),
        };
        say(reply).await?;
        return Ok(());
    }

    let printers = fleet.printers();
    if printers.is_empty() {
        say(
            ":resin-printer: No printers have been discovered yet. Say `refresh` to scan again."
                .into(),
        )
        .await?;
        return Ok(());
    }
    let selected: Vec<&Printer> = printers
        .iter()
        .filter(|p| commands::matches(p, &filters))
        .collect();
    if selected.is_empty() {
        let known: Vec<String> = printers.iter().map(render::printer_label).collect();
        say(format!(
            ":mag: No printers matched {}.\n_Known printers: {}_\n\
             _Say `refresh` to scan for missing printers, or `help` for usage._",
            filters.join(", "),
            known.join(", ")
        ))
        .await?;
        return Ok(());
    }

    let what = if screenshot {
        "status and snapshots"
    } else {
        "status"
    };
    let mut header = format!(
        ":resin-printer: Fetching {what} for {} printer(s)",
        selected.len()
    );
    if !filters.is_empty() {
        header.push_str(&format!(" matching {}", filters.join(", ")));
    }
    say(format!("{header}…")).await?;

    // One printer at a time: captures take turns anyway, and the replies keep their order.
    for printer in selected {
        post_printer(fleet, chat, channel, thread, printer, screenshot, zone).await?;
    }
    Ok(())
}

async fn post_printer<F: Fleet, C: Chat, Tz: TimeZone>(
    fleet: &F,
    chat: &C,
    channel: &str,
    thread: &str,
    printer: &Printer,
    screenshot: bool,
    zone: &Tz,
) -> Result<(), SlackError>
where
    Tz::Offset: std::fmt::Display,
{
    let mut text = render::printer_text(printer, zone);
    if !screenshot {
        chat.post(channel, &text, Some(thread)).await?;
        return Ok(());
    }
    match fleet.screenshot(printer.ip).await {
        Ok(shot) => {
            if shot.damage > 0.0 {
                text.push_str(&smeared(shot.damage));
            }
            let upload = Upload {
                channel_id: channel.to_owned(),
                thread_ts: Some(thread.to_owned()),
                jpeg: shot.jpeg,
                filename: snapshot_name(printer.ip),
                title: render::printer_label(printer),
                comment: Some(text.clone()),
            };
            // A failed upload still gets the status through, with the reason.
            if let Err(e) = chat.upload(upload).await {
                log::warn!("Failed to upload a screenshot to {channel}: {e}");
                let text = format!("{text}\n_:camera_with_flash: Screenshot upload failed: {e}_");
                chat.post(channel, &text, Some(thread)).await?;
            }
        }
        Err(e) => {
            let text = format!("{text}\n_:camera_with_flash: Screenshot unavailable: {e}_");
            chat.post(channel, &text, Some(thread)).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use serde_json::{Value, json};

    use super::*;
    use crate::bot::fakes::{FakeChat, FakeFleet};
    use crate::printers::{Refresh, RefreshState};
    use crate::test_support::{golden, printer, zone};

    fn fleet(case: &Value) -> FakeFleet {
        let printers = case["printers"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(ip, view)| printer(ip, view))
            .collect();
        let refresh = case["refresh"].as_object().map(|result| {
            let views = |key: &str| -> Vec<(Printer, Value)> {
                result[key]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(ip, v)| (printer(ip, v), v.clone()))
                    .collect()
            };
            Refresh {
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
            }
        });
        let screenshots = case["screenshots"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(ip, shot)| {
                let ip: Ipv4Addr = ip.parse().unwrap();
                let shot = match shot["jpeg"].as_str() {
                    Some(jpeg) => Ok((jpeg.as_bytes().to_vec(), shot["damage"].as_f64().unwrap())),
                    None => Err(shot["error"].as_str().unwrap().to_owned()),
                };
                (ip, shot)
            })
            .collect();
        FakeFleet {
            printers,
            refresh_fails: case["refresh_error"].is_string(),
            refresh,
            screenshots,
        }
    }

    #[tokio::test]
    async fn answers_as_the_python_did() {
        for case in golden("mentions.json").1.as_array().unwrap() {
            let event = &case["event"];
            let mention = Mention {
                channel: event["channel"].as_str().unwrap().into(),
                ts: event["ts"].as_str().unwrap().into(),
                thread_ts: event["thread_ts"].as_str().map(str::to_owned),
                text: event["text"].as_str().unwrap().into(),
            };
            let chat = FakeChat::default();
            answer(&fleet(case), &chat, &mention, &zone())
                .await
                .unwrap();

            // The Python's say() was chat.postMessage to the mention's channel.
            let theirs: Vec<Value> = case["calls"]
                .as_array()
                .unwrap()
                .iter()
                .map(|call| match call["call"].as_str() {
                    Some("say") => json!({
                        "call": "chat.postMessage",
                        "channel": mention.channel,
                        "text": call["text"],
                        "thread_ts": call["thread_ts"],
                    }),
                    _ => call.clone(),
                })
                .collect();
            let ours = chat.calls.lock().unwrap().clone();
            assert_eq!(ours.len(), theirs.len(), "{}: {ours:#?}", case["case"]);
            for (n, (o, t)) in ours.iter().zip(&theirs).enumerate() {
                assert_eq!(o, t, "{} call {n}", case["case"]);
            }
        }
    }
}
