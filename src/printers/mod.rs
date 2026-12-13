//! The printer part: finds the SDCP printers on the LAN, keeps a connection to each, and
//! takes camera snapshots. The rest of the program sees only `Printers` and the types here;
//! the SDCP wire stays inside this module.

mod capture;
mod connection;
mod discovery;
mod registry;
pub mod sdcp;

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

pub use capture::{CaptureError, Screenshot};
pub use discovery::discover;
pub use registry::{Printers, RefreshError};
pub use sdcp::{PrintInfo, Status};

/// One printer as it is now.
#[derive(Clone, Debug, PartialEq)]
pub struct Printer {
    pub ip: Ipv4Addr,
    pub name: Option<String>,
    pub machine_name: Option<String>,
    pub mainboard_id: Option<String>,
    pub link: Link,
    /// The last status it sent; with `Link::Disconnected` it is not live.
    pub status: Option<Status>,
}

/// Whether a printer's status is live.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Link {
    Connected,
    /// Not connected now. `last_status_at` is when its status arrived, if it ever sent one.
    Disconnected {
        last_status_at: Option<SystemTime>,
    },
}

/// What a discovery pass found, as `refresh` reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct Refresh {
    pub kept: Vec<(Printer, RefreshState)>,
    pub removed: Vec<Printer>,
}

/// How a printer that was kept by a discovery pass stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshState {
    /// Seen for the first time.
    New,
    /// Answered while not connected; its connection is retried now.
    Reconnected,
    /// Answered, and connected.
    Active,
    /// Didn't answer, but kept: still connected, or a background pass.
    NoReply,
}

impl RefreshState {
    pub fn as_str(self) -> &'static str {
        match self {
            RefreshState::New => "new",
            RefreshState::Reconnected => "reconnected",
            RefreshState::Active => "active",
            RefreshState::NoReply => "no_reply",
        }
    }
}

impl fmt::Display for RefreshState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Addresses and times. `Default` holds the values the Python used; tests shorten them.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The printers' websocket port.
    pub ws_port: u16,
    /// Where the discovery probe goes.
    pub discovery_target: SocketAddr,
    /// A discovery pass ends after this long with no reply...
    pub discovery_quiet: Duration,
    /// ...or after this long in all, even if replies keep coming.
    pub discovery_limit: Duration,
    /// Background discovery runs this often once a printer is known...
    pub discovery_every: Duration,
    /// ...and this often until then (say the WiFi isn't up yet at boot).
    pub discovery_every_while_none: Duration,
    /// Ask for status this often: an idle printer only answers, never sends by itself.
    pub status_every: Duration,
    /// The printer answers every status request with a status, so this long without one
    /// means the connection is no use even if the socket hasn't noticed. Other messages
    /// don't count: they don't show that the status is current.
    pub silence_limit: Duration,
    /// Limit on the TCP connect and websocket handshake together.
    pub connect_timeout: Duration,
    /// Limit on sending one request.
    pub send_timeout: Duration,
    /// Wait between connection attempts, doubling from the first value up to the second.
    pub retry_min: Duration,
    pub retry_max: Duration,
    /// The ffmpeg program snapshots use.
    pub ffmpeg: PathBuf,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            ws_port: 3030,
            discovery_target: SocketAddr::from((Ipv4Addr::BROADCAST, 3000)),
            discovery_quiet: Duration::from_secs(5),
            discovery_limit: Duration::from_secs(30),
            discovery_every: Duration::from_secs(300),
            discovery_every_while_none: Duration::from_secs(30),
            status_every: Duration::from_secs(30),
            silence_limit: Duration::from_secs(90),
            connect_timeout: Duration::from_secs(10),
            send_timeout: Duration::from_secs(10),
            retry_min: Duration::from_secs(5),
            retry_max: Duration::from_secs(60),
            ffmpeg: PathBuf::from("ffmpeg"),
        }
    }
}

/// Takes one screenshot from printer `ip`, outside the running service: the `snapshot`
/// command's way in. The service itself goes through `Printers::screenshot`.
pub async fn snapshot_once(
    settings: &Settings,
    ip: Ipv4Addr,
    mainboard_id: Option<&str>,
) -> Result<Screenshot, CaptureError> {
    capture::capture(settings, ip, mainboard_id).await
}

impl Printer {
    /// The name to call it by: its name, its model, or its address.
    pub fn display_name(&self) -> String {
        self.name
            .clone()
            .or_else(|| self.machine_name.clone())
            .unwrap_or_else(|| self.ip.to_string())
    }
}
