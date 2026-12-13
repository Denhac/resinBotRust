mod bot;
mod printers;
mod slack;
mod supervise;
#[cfg(test)]
mod test_support;

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use sd_notify::NotifyState;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{MissedTickBehavior, interval};

use crate::bot::mention::Mention;
use crate::bot::{Chat, Upload};
use crate::printers::{Printers, Settings};
use crate::slack::Slack;

/// How often systemd's watchdog hears that all is well (the unit's WatchdogSec is 60).
const WATCHDOG_EVERY: Duration = Duration::from_secs(15);
/// How long stopping waits for a capture in progress to finish and switch its camera stream
/// off. Most take seconds; one on a poor link can take two minutes. It stays under the unit's
/// TimeoutStopSec (90 s), after which systemd kills the process.
const CAPTURE_GRACE: Duration = Duration::from_secs(80);

#[derive(Parser)]
#[command(
    version,
    about = "Slack bot for SDCP resin printers: status, camera snapshots and print notices"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the service: keep a connection to every printer and post print transitions.
    Run {
        /// Run without Slack (shadow mode): log each post instead of sending it, and take no
        /// snapshots.
        #[arg(long)]
        no_slack: bool,
    },
    /// Find the printers on the network once, and list them.
    Discover,
    /// Take one snapshot from a printer's camera. It may be refused while the service is
    /// taking one of its own.
    Snapshot {
        /// The printer's IP address, or a word of its name or model.
        printer: String,
        /// Where to write the JPEG.
        #[arg(short, long, default_value = "snapshot.jpg")]
        output: PathBuf,
    },
    /// Check the Slack setup end to end: both tokens, then a test post with one printer's
    /// snapshot in NOTIFY_CHANNEL, the way a completed print is posted. Needs the settings
    /// file: sudo sh -c 'set -a; . /etc/resinbot/resinbot.env; resinbot test left'
    Test {
        /// The printer's IP address, or a word of its name or model.
        printer: String,
    },
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Run { no_slack } => run(no_slack).await,
        Command::Discover => discover().await,
        Command::Snapshot { printer, output } => snapshot(&printer, &output).await,
        Command::Test { printer } => test(&printer).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log::error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

/// The channel print transitions go to: NOTIFY_CHANNEL, `#bots` when it is unset, and none
/// when it is set but empty.
fn notify_channel() -> Option<String> {
    match std::env::var("NOTIFY_CHANNEL") {
        Ok(channel) if channel.is_empty() => None,
        Ok(channel) => Some(channel),
        Err(_) => Some("#bots".to_owned()),
    }
}

/// The service. Every long-running task is held here: if any of them ends, the process
/// exits non-zero and systemd starts it again. The watchdog hears from this loop only while
/// the runtime is responsive.
async fn run(no_slack: bool) -> Result<()> {
    let printers = Printers::new(Settings::default());
    let mut tasks: JoinSet<String> = JoinSet::new();
    let discovery = printers.clone();
    tasks.spawn(async move {
        discovery.discover_forever().await;
        "discovery stopped".to_owned()
    });
    let channel = notify_channel();

    if no_slack {
        if let Some(channel) = channel {
            let watched = printers.clone();
            tasks.spawn(async move {
                bot::watch_shadow(watched, channel).await;
                "the watcher stopped".to_owned()
            });
        }
        log::info!(
            "resinbot {} running without Slack: posts go to this log",
            env!("CARGO_PKG_VERSION")
        );
    } else {
        let slack = Slack::new(
            token("SLACK_BOT_TOKEN")?,
            token("SLACK_APP_TOKEN")?,
            std::env::var("SLACK_DEBUG_RECONNECTS").is_ok_and(|v| v == "1"),
        )?;
        match slack.check_bot_token().await {
            Err(e) if Slack::refuses_token(&e) => bail!("Slack refused SLACK_BOT_TOKEN: {e}"),
            // No network yet, say at boot: carry on, and let the connection loop retry.
            Err(e) => log::warn!("Couldn't check the bot token with Slack yet: {e}"),
            Ok(()) => {}
        }
        let (mentions_tx, mentions) = mpsc::channel(32);
        let listening = slack.clone();
        tasks.spawn(async move {
            let refused = slack::listen(listening, mentions_tx).await;
            format!("Slack refused SLACK_APP_TOKEN ({refused})")
        });
        tasks.spawn(answer_mentions(printers.clone(), slack.clone(), mentions));
        match channel {
            Some(channel) => {
                log::info!("Posting print transitions to {channel}.");
                let (watched, posting) = (printers.clone(), slack.clone());
                tasks.spawn(async move {
                    bot::watch(watched, posting, channel).await;
                    "the watcher stopped".to_owned()
                });
            }
            None => log::info!("NOTIFY_CHANNEL is empty, so print transitions aren't posted"),
        }
        log::info!("resinbot {} started", env!("CARGO_PKG_VERSION"));
    }
    supervise::notify(NotifyState::Ready);

    let mut watchdog = interval(WATCHDOG_EVERY);
    watchdog.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let stop = supervise::stop_requested();
    tokio::pin!(stop);
    loop {
        tokio::select! {
            ended = tasks.join_next() => {
                let why = match ended {
                    Some(Ok(why)) => why,
                    Some(Err(e)) => format!("a task crashed: {e}"),
                    None => "no tasks are left".to_owned(),
                };
                bail!("{why}; exiting so that systemd starts the service again");
            }
            _ = watchdog.tick() => supervise::notify(NotifyState::Watchdog),
            () = &mut stop => {
                supervise::notify(NotifyState::Stopping);
                log::info!("Stopping");
                printers.wait_for_capture(CAPTURE_GRACE).await;
                return Ok(());
            }
        }
    }
}

/// A Slack token from the environment, refusing the example file's placeholder.
fn token(name: &str) -> Result<String> {
    match std::env::var(name) {
        Ok(token) if !token.is_empty() && !token.contains("replace-me") => Ok(token),
        _ => {
            bail!("{name} isn't set; add it to /etc/resinbot/resinbot.env, or run with --no-slack")
        }
    }
}

/// Answers each mention in a task of its own: a snapshot can take a minute, and a slow or
/// failed answer must not hold up the next.
async fn answer_mentions(
    printers: Printers,
    slack: Slack,
    mut mentions: mpsc::Receiver<Mention>,
) -> String {
    while let Some(mention) = mentions.recv().await {
        let (printers, slack) = (printers.clone(), slack.clone());
        tokio::spawn(async move {
            if let Err(e) = bot::mention::answer(&printers, &slack, &mention, &chrono::Local).await
            {
                log::warn!("Couldn't answer a mention in {}: {e}", mention.channel);
            }
        });
    }
    "the mention handler stopped".to_owned()
}

async fn discover() -> Result<()> {
    let settings = Settings::default();
    let found = printers::discover(
        settings.discovery_target,
        settings.discovery_quiet,
        settings.discovery_limit,
    )
    .await
    .context("discovery failed")?;
    if found.is_empty() {
        println!("No printers answered.");
    }
    for (ip, identity) in found {
        println!(
            "{ip:<15}  {:<20}  {:<20}  mainboard {}",
            identity.name.as_deref().unwrap_or("-"),
            identity.machine_name.as_deref().unwrap_or("-"),
            identity.mainboard_id.as_deref().unwrap_or("-"),
        );
    }
    Ok(())
}

/// The one printer that answers discovery and matches `wanted`: its IP, or a word of its
/// name or model.
async fn find_printer(wanted: &str) -> Result<(Ipv4Addr, printers::sdcp::Identity)> {
    let settings = Settings::default();
    let found = printers::discover(
        settings.discovery_target,
        settings.discovery_quiet,
        settings.discovery_limit,
    )
    .await
    .context("discovery failed")?;
    let word = wanted.to_lowercase();
    let mut matches: Vec<_> = found
        .iter()
        .filter(|(ip, identity)| match wanted.parse::<Ipv4Addr>() {
            Ok(address) => *ip == address,
            Err(_) => [&identity.name, &identity.machine_name]
                .into_iter()
                .flatten()
                .any(|n| n.to_lowercase().contains(&word)),
        })
        .cloned()
        .collect();
    if matches.len() != 1 {
        let names: Vec<String> = found
            .iter()
            .map(|(ip, id)| format!("{} ({ip})", id.name.as_deref().unwrap_or("unnamed")))
            .collect();
        bail!(
            "{} printers match {wanted:?}; the printers that answered: {}",
            matches.len(),
            if names.is_empty() {
                "none".to_owned()
            } else {
                names.join(", ")
            }
        );
    }
    Ok(matches.remove(0))
}

async fn snapshot(wanted: &str, output: &Path) -> Result<()> {
    let settings = Settings::default();
    let (ip, identity) = find_printer(wanted).await?;
    let shot = printers::snapshot_once(&settings, ip, identity.mainboard_id.as_deref()).await?;
    std::fs::write(output, &shot.jpeg).with_context(|| format!("writing {}", output.display()))?;
    println!(
        "Saved a {} byte snapshot of {ip} to {} ({:.0}% concealed).",
        shot.jpeg.len(),
        output.display(),
        shot.damage * 100.0
    );
    Ok(())
}

/// Checks the Slack setup end to end, step by step.
async fn test(wanted: &str) -> Result<()> {
    let channel =
        notify_channel().context("NOTIFY_CHANNEL is empty, so there is nowhere to post")?;
    let slack = Slack::new(token("SLACK_BOT_TOKEN")?, token("SLACK_APP_TOKEN")?, false)?;
    slack
        .check_bot_token()
        .await
        .context("checking SLACK_BOT_TOKEN")?;
    println!("ok  the bot token works");
    slack
        .check_app_token()
        .await
        .context("checking SLACK_APP_TOKEN")?;
    println!("ok  the app token opens Socket Mode");

    let (ip, identity) = find_printer(wanted).await?;
    let name = identity.name.clone().unwrap_or_else(|| ip.to_string());
    let shot = printers::snapshot_once(&Settings::default(), ip, identity.mainboard_id.as_deref())
        .await
        .context("taking a snapshot")?;
    println!(
        "ok  a snapshot of {name}: {} bytes, {:.0}% concealed",
        shot.jpeg.len(),
        shot.damage * 100.0
    );

    let version = env!("CARGO_PKG_VERSION");
    let text = format!(":test_tube: resinbot {version}: a test post; the snapshot follows.");
    let id = slack
        .post(&channel, &text, None)
        .await
        .with_context(|| format!("posting to {channel}"))?;
    println!("ok  posted to {channel} (its ID is {id})");
    let upload = Upload {
        channel_id: id,
        thread_ts: None,
        jpeg: shot.jpeg,
        filename: bot::snapshot_name(ip),
        title: name.clone(),
        comment: Some(format!(
            ":test_tube: resinbot {version}: a test snapshot of *{name}*"
        )),
    };
    slack
        .upload(upload)
        .await
        .with_context(|| format!("uploading the snapshot to {channel}"))?;
    println!("ok  uploaded the snapshot to {channel}");
    Ok(())
}
