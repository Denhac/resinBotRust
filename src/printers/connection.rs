//! One printer's connection: a websocket kept open for as long as the printer is known.
//!
//! `keep_connected` is the only loop, and it never gives up. A session that ends for any
//! reason (a closed socket, an error, a printer gone silent, even a panic) leads to the
//! same thing: a short wait, then a new connection. The wait doubles while connecting
//! fails, and a discovery pass that hears from the printer cuts it short.
//!
//! A printer counts as connected from its first status, not from the handshake, and stays
//! so only while statuses keep coming. So its status is never shown as live before it has
//! been refreshed, and a printer that accepts and then hangs up or says nothing counts as
//! a failed attempt: it backs off, and is logged once.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, timeout};
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::registry::Shared;
use super::sdcp;
use crate::supervise::AbortOnDrop;

/// How a session ended.
enum Ended {
    /// It never connected (no status came), for this reason.
    NotConnected(String),
    /// It was connected, and then lost the connection for this reason.
    Lost(String),
    /// The printer is no longer known.
    Forgotten,
}

/// Keeps printer `ip` (registry entry `id`) connected until the task is dropped or the
/// entry goes away.
pub(super) async fn keep_connected(shared: Arc<Shared>, ip: Ipv4Addr, id: u64, retry: Arc<Notify>) {
    let settings = &shared.settings;
    let mut delay = settings.retry_min;
    let mut failures: u32 = 0;
    loop {
        // A session runs as a task of its own, so a panic in it ends only the session.
        let mut session = AbortOnDrop::new(tokio::spawn(run_session(
            Arc::clone(&shared),
            ip,
            id,
            failures,
        )));
        let ended = match session.join().await {
            Ok(ended) => ended,
            Err(e) => Ended::NotConnected(format!("the connection task crashed: {e}")),
        };
        shared.set_connected(ip, id, false);
        let connected = match ended {
            Ended::Forgotten => return,
            Ended::Lost(why) => {
                log::warn!("Lost connection to printer at {ip}: {why}");
                delay = settings.retry_min;
                failures = 0;
                true
            }
            Ended::NotConnected(why) => {
                failures += 1;
                // A printer that is switched off fails every minute; say so once.
                if failures == 1 {
                    log::warn!("Can't connect to printer at {ip}, will keep retrying: {why}");
                }
                false
            }
        };
        if !shared.is_current(ip, id) {
            return;
        }
        tokio::select! {
            _ = sleep(delay) => {}
            _ = retry.notified() => {}
        }
        if !connected {
            delay = (delay * 2).min(settings.retry_max);
        }
    }
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Connects, then keeps the printer's entry current until the connection fails.
async fn run_session(shared: Arc<Shared>, ip: Ipv4Addr, id: u64, failures: u32) -> Ended {
    let settings = &shared.settings;
    let url = format!("ws://{ip}:{}/websocket", settings.ws_port);
    let mut socket = match timeout(
        settings.connect_timeout,
        tokio_tungstenite::connect_async(&url),
    )
    .await
    {
        Ok(Ok((socket, _))) => socket,
        Ok(Err(e)) => return Ended::NotConnected(e.to_string()),
        Err(_) => {
            return Ended::NotConnected(format!("no answer within {:?}", settings.connect_timeout));
        }
    };
    let mut connected = false;
    let ended = converse(&shared, ip, id, &mut socket, failures, &mut connected).await;
    // The socket may be dead; don't wait long to close it politely.
    let _ = timeout(Duration::from_secs(1), socket.close(None)).await;
    match ended {
        Ended::Lost(why) if !connected => Ended::NotConnected(why),
        ended => ended,
    }
}

/// Asks for status until the connection fails. `connected` is set once a status arrives.
async fn converse(
    shared: &Shared,
    ip: Ipv4Addr,
    id: u64,
    socket: &mut Socket,
    failures: u32,
    connected: &mut bool,
) -> Ended {
    let settings = &shared.settings;
    // Ask for attributes once, so the names are known promptly. Status is asked for at
    // once too: the interval's first tick is immediate.
    if let Err(why) = send(shared, ip, id, socket, sdcp::CMD_ATTRIBUTES).await {
        return why;
    }
    let mut ask_status = interval(settings.status_every);
    ask_status.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_status = Instant::now();
    loop {
        let silence_left = settings.silence_limit.saturating_sub(last_status.elapsed());
        tokio::select! {
            _ = ask_status.tick() => {
                if let Err(why) = send(shared, ip, id, socket, sdcp::CMD_STATUS).await {
                    return why;
                }
            }
            frame = timeout(silence_left, socket.next()) => {
                let frame = match frame {
                    Err(_) => {
                        return Ended::Lost(format!("no status for {}s", settings.silence_limit.as_secs()));
                    }
                    Ok(None) => return Ended::Lost("the printer closed the connection".into()),
                    Ok(Some(Err(e))) => return Ended::Lost(e.to_string()),
                    Ok(Some(Ok(frame))) => frame,
                };
                match frame {
                    // Text that isn't JSON has nothing to read.
                    Frame::Text(text) => if let Some(message) = sdcp::classify(&text) {
                        let is_status = matches!(message, sdcp::Message::Status { .. });
                        if !shared.record(ip, id, message) {
                            return Ended::Forgotten;
                        }
                        if is_status {
                            last_status = Instant::now();
                            if !*connected {
                                if !now_connected(shared, ip, id, failures) {
                                    return Ended::Forgotten;
                                }
                                *connected = true;
                            }
                        }
                    }
                    Frame::Close(_) => return Ended::Lost("the printer closed the connection".into()),
                    _ => {}
                }
            }
        }
    }
}

/// Marks the printer connected, now that its status is fresh. `false` when it is no longer
/// known.
fn now_connected(shared: &Shared, ip: Ipv4Addr, id: u64, failures: u32) -> bool {
    if !shared.set_connected(ip, id, true) {
        return false;
    }
    if failures > 0 {
        log::info!("Connected to printer at {ip}, after {failures} failed attempt(s)");
    } else {
        log::info!("Connected to printer at {ip}");
    }
    true
}

async fn send(
    shared: &Shared,
    ip: Ipv4Addr,
    id: u64,
    socket: &mut Socket,
    cmd: u32,
) -> Result<(), Ended> {
    let Some(mainboard_id) = shared.mainboard_id(ip, id) else {
        return Err(Ended::Forgotten);
    };
    let request = sdcp::request(mainboard_id.as_deref(), cmd, json!({}));
    match timeout(
        shared.settings.send_timeout,
        socket.send(Frame::text(request.text)),
    )
    .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(Ended::Lost(format!("sending failed: {e}"))),
        Err(_) => Err(Ended::Lost("sending timed out".into())),
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    use crate::printers::sdcp::Identity;
    use crate::printers::{Link, Printers, Settings};
    use crate::test_support::{eventually, sdcp_messages};

    use super::*;

    /// How the fake printer treats the connection with this (zero-based) number.
    #[derive(Clone, Copy)]
    enum Behaviour {
        /// Answers status and attributes requests, as the recorded idle printer did.
        Answer,
        /// The same, but sends a status only the first time. Later status requests get
        /// only their acknowledgement.
        StatusOnce,
        /// Accepts, then never sends anything.
        Silent,
        /// Accepts, then closes at once.
        Close,
        /// Takes the TCP connection but never answers the websocket handshake.
        Hang,
    }

    struct FakePrinter {
        port: u16,
        connections: Arc<AtomicUsize>,
    }

    /// A printer on 127.0.0.1 that treats its n-th connection as `plan(n)` says.
    async fn fake_printer(plan: fn(usize) -> Behaviour) -> FakePrinter {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&connections);
        let session = sdcp_messages("sdcp/session-idle.tsv");
        tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let n = count.fetch_add(1, Ordering::SeqCst);
                let session = session.clone();
                tokio::spawn(async move {
                    if let Behaviour::Hang = plan(n) {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        drop(tcp);
                        return;
                    }
                    let Ok(mut socket) = accept_async(tcp).await else {
                        return;
                    };
                    match plan(n) {
                        Behaviour::Hang => {}
                        Behaviour::Close => {
                            let _ = socket.close(None).await;
                        }
                        Behaviour::Silent => while socket.next().await.is_some() {},
                        Behaviour::Answer | Behaviour::StatusOnce => {
                            let mut statuses = 0;
                            while let Some(Ok(Frame::Text(request))) = socket.next().await {
                                let request: serde_json::Value =
                                    serde_json::from_str(&request).unwrap();
                                // session-idle: cmd 1's response and attributes, cmd 0's
                                // response and status.
                                let answer = match request["Data"]["Cmd"].as_u64() {
                                    Some(1) => &session[0..2],
                                    _ if statuses > 0
                                        && matches!(plan(n), Behaviour::StatusOnce) =>
                                    {
                                        &session[2..3]
                                    }
                                    _ => {
                                        statuses += 1;
                                        &session[2..4]
                                    }
                                };
                                for message in answer {
                                    if socket.send(Frame::text(message.clone())).await.is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                });
            }
        });
        FakePrinter { port, connections }
    }

    fn quick(port: u16) -> Settings {
        Settings {
            ws_port: port,
            discovery_target: SocketAddr::from(([127, 0, 0, 1], 9)),
            status_every: Duration::from_millis(100),
            silence_limit: Duration::from_millis(400),
            connect_timeout: Duration::from_millis(300),
            send_timeout: Duration::from_millis(300),
            retry_min: Duration::from_millis(50),
            retry_max: Duration::from_millis(200),
            ..Settings::default()
        }
    }

    fn track(printers: &Printers) {
        printers.apply(vec![(Ipv4Addr::LOCALHOST, Identity::default())], false);
    }

    fn only(printers: &Printers) -> crate::printers::Printer {
        printers.printers().into_iter().next().expect("one printer")
    }

    #[tokio::test]
    async fn connects_and_keeps_status_and_names() {
        let printer = fake_printer(|_| Behaviour::Answer).await;
        let printers = Printers::new(quick(printer.port));
        track(&printers);
        eventually("status and names", || {
            let p = only(&printers);
            p.link == Link::Connected
                && p.status.is_some()
                && p.name.as_deref() == Some("resin-left")
        })
        .await;
        assert_eq!(
            only(&printers).mainboard_id.as_deref(),
            Some("0123456789ab0011")
        );
    }

    #[tokio::test]
    async fn a_silent_printer_is_dropped_and_reconnected() {
        let printer = fake_printer(|n| {
            if n == 0 {
                Behaviour::Silent
            } else {
                Behaviour::Answer
            }
        })
        .await;
        let printers = Printers::new(quick(printer.port));
        track(&printers);
        eventually("the first, silent connection", || {
            printer.connections.load(Ordering::SeqCst) == 1
        })
        .await;
        eventually("a status over a second connection", || {
            printer.connections.load(Ordering::SeqCst) >= 2 && only(&printers).status.is_some()
        })
        .await;
        assert_eq!(only(&printers).link, Link::Connected);
    }

    #[tokio::test]
    async fn a_printer_is_connected_only_once_it_sends_a_status() {
        let printer = fake_printer(|_| Behaviour::Silent).await;
        let printers = Printers::new(quick(printer.port));
        track(&printers);
        eventually("a websocket open", || {
            printer.connections.load(Ordering::SeqCst) == 1
        })
        .await;
        tokio::time::sleep(Duration::from_millis(150)).await; // within the 400 ms limit
        assert_eq!(printer.connections.load(Ordering::SeqCst), 1);
        assert_ne!(only(&printers).link, Link::Connected);
    }

    #[tokio::test]
    async fn acknowledgements_alone_dont_keep_a_printer_connected() {
        // The status stops coming, but every request is still acknowledged: without a
        // status for 400 ms, the connection is no use and is replaced.
        let printer = fake_printer(|_| Behaviour::StatusOnce).await;
        let printers = Printers::new(quick(printer.port));
        track(&printers);
        eventually("connected", || only(&printers).link == Link::Connected).await;
        eventually("a second connection", || {
            printer.connections.load(Ordering::SeqCst) >= 2
        })
        .await;
    }

    #[tokio::test]
    async fn a_printer_that_keeps_hanging_up_is_retried_ever_more_slowly() {
        let printer = fake_printer(|_| Behaviour::Close).await;
        let printers = Printers::new(Settings {
            retry_min: Duration::from_millis(100),
            retry_max: Duration::from_secs(1),
            ..quick(printer.port)
        });
        track(&printers);
        // Waits of 100, 200, 400 and 800 ms: 4 or 5 attempts in 1.2 s, not 12.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let attempts = printer.connections.load(Ordering::SeqCst);
        assert!((3..=5).contains(&attempts), "{attempts} attempts");
        assert_ne!(only(&printers).link, Link::Connected);
    }

    #[tokio::test]
    async fn a_closed_connection_is_reopened() {
        let printer = fake_printer(|n| {
            if n < 2 {
                Behaviour::Close
            } else {
                Behaviour::Answer
            }
        })
        .await;
        let printers = Printers::new(quick(printer.port));
        track(&printers);
        eventually("connected on the third try", || {
            printer.connections.load(Ordering::SeqCst) >= 3
                && only(&printers).link == Link::Connected
        })
        .await;
    }

    #[tokio::test]
    async fn keeps_trying_a_printer_that_is_off_and_says_when_it_was_last_heard() {
        // Nothing listens on this port: every attempt fails.
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let printers = Printers::new(quick(port));
        track(&printers);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(
            only(&printers).link,
            Link::Disconnected {
                last_status_at: None
            }
        );
        assert_eq!(
            printers.printers().len(),
            1,
            "background passes keep it listed"
        );
    }

    #[tokio::test]
    async fn a_discovery_reply_cuts_the_wait_short() {
        let printer = fake_printer(|n| {
            if n == 0 {
                Behaviour::Close
            } else {
                Behaviour::Answer
            }
        })
        .await;
        let printers = Printers::new(Settings {
            retry_min: Duration::from_secs(30),
            retry_max: Duration::from_secs(60),
            ..quick(printer.port)
        });
        track(&printers);
        eventually("the first connection", || {
            printer.connections.load(Ordering::SeqCst) == 1
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            printer.connections.load(Ordering::SeqCst),
            1,
            "waiting 30 s to retry"
        );
        track(&printers); // the printer answered a discovery pass
        eventually("reconnected at once", || {
            only(&printers).link == Link::Connected
        })
        .await;
    }

    #[tokio::test]
    async fn a_forgotten_printer_is_left_alone() {
        // Never connected, so a refresh that doesn't hear from it forgets it.
        let printer = fake_printer(|_| Behaviour::Hang).await;
        let printers = Printers::new(quick(printer.port));
        track(&printers);
        eventually("a first attempt", || {
            printer.connections.load(Ordering::SeqCst) >= 1
        })
        .await;
        let refresh = printers.apply(vec![], true);
        assert_eq!(refresh.removed.len(), 1);
        assert!(printers.printers().is_empty());
        tokio::time::sleep(Duration::from_millis(100)).await;
        let attempts = printer.connections.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            printer.connections.load(Ordering::SeqCst),
            attempts,
            "no more attempts"
        );
    }
}
