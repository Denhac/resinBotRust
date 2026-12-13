mod bot;
mod printers;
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
use tokio::task::JoinSet;
use tokio::time::{MissedTickBehavior, interval};

use crate::printers::{Printers, Settings};

/// How often systemd's watchdog hears that all is well (the unit's WatchdogSec is 60).
const WATCHDOG_EVERY: Duration = Duration::from_secs(15);
/// How long stopping waits for a capture in progress to switch its camera stream off.
const CAPTURE_GRACE: Duration = Duration::from_secs(10);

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
        /// Run without Slack: log each post instead of sending it, and take no snapshots.
        /// Slack itself comes in phase 2, so for now this is required.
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
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Run { no_slack } => run(no_slack).await,
        Command::Discover => discover().await,
        Command::Snapshot { printer, output } => snapshot(&printer, &output).await,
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
    if !no_slack {
        bail!("Slack isn't built yet (phase 2); run with --no-slack");
    }
    let printers = Printers::new(Settings::default());
    let mut tasks: JoinSet<&'static str> = JoinSet::new();
    let discovery = printers.clone();
    tasks.spawn(async move {
        discovery.discover_forever().await;
        "discovery"
    });
    match notify_channel() {
        Some(channel) => {
            let watched = printers.clone();
            tasks.spawn(async move {
                bot::watch_shadow(watched, channel).await;
                "the watcher"
            });
        }
        None => log::info!("NOTIFY_CHANNEL is empty, so print transitions aren't posted"),
    }
    log::info!(
        "resinbot {} running without Slack: posts go to this log",
        env!("CARGO_PKG_VERSION")
    );
    supervise::notify(NotifyState::Ready);

    let mut watchdog = interval(WATCHDOG_EVERY);
    watchdog.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let stop = supervise::stop_requested();
    tokio::pin!(stop);
    loop {
        tokio::select! {
            ended = tasks.join_next() => {
                let why = match ended {
                    Some(Ok(task)) => format!("{task} stopped"),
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

async fn discover() -> Result<()> {
    let settings = Settings::default();
    let found = printers::discover(settings.discovery_target, settings.discovery_quiet)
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

async fn snapshot(wanted: &str, output: &Path) -> Result<()> {
    let settings = Settings::default();
    let found = printers::discover(settings.discovery_target, settings.discovery_quiet)
        .await
        .context("discovery failed")?;
    let word = wanted.to_lowercase();
    let matches: Vec<_> = found
        .iter()
        .filter(|(ip, identity)| match wanted.parse::<Ipv4Addr>() {
            Ok(address) => *ip == address,
            Err(_) => [&identity.name, &identity.machine_name]
                .into_iter()
                .flatten()
                .any(|n| n.to_lowercase().contains(&word)),
        })
        .collect();
    let [(ip, identity)] = matches.as_slice() else {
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
    };
    let shot = printers::snapshot_once(&settings, *ip, identity.mainboard_id.as_deref()).await?;
    std::fs::write(output, &shot.jpeg).with_context(|| format!("writing {}", output.display()))?;
    println!(
        "Saved a {} byte snapshot of {ip} to {} ({:.0}% concealed).",
        shot.jpeg.len(),
        output.display(),
        shot.damage * 100.0
    );
    Ok(())
}
