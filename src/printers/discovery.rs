//! Finding printers: broadcast the SDCP probe and collect replies until none arrive for a
//! while.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::time::timeout;

use super::sdcp::{self, Identity};

/// Sends the probe to `target` and returns each printer that answered, in the order they
/// answered, until `quiet` passes with no reply.
pub async fn discover(
    target: SocketAddr,
    quiet: Duration,
) -> io::Result<Vec<(Ipv4Addr, Identity)>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    socket.set_broadcast(true)?;
    socket.send_to(sdcp::PROBE, target).await?;

    let mut found: Vec<(Ipv4Addr, Identity)> = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(received) = timeout(quiet, socket.recv_from(&mut buf)).await {
        let (len, from) = received?;
        let IpAddr::V4(ip) = from.ip() else { continue };
        if found.iter().any(|(known, _)| *known == ip) {
            continue;
        }
        let identity = sdcp::parse_discovery_reply(&buf[..len]);
        log::debug!(
            "Printer found: {} at {ip} (mainboard: {})",
            identity
                .name
                .as_deref()
                .or(identity.machine_name.as_deref())
                .unwrap_or("unnamed"),
            identity.mainboard_id.as_deref().unwrap_or("unknown"),
        );
        found.push((ip, identity));
    }
    log::debug!("Discovery complete. Found {} printer(s).", found.len());
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::testdata;

    #[tokio::test]
    async fn collects_each_reply_once() {
        let printer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = printer.local_addr().unwrap();
        let reply = testdata("sdcp/discovery-left.json");
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            let (len, from) = printer.recv_from(&mut buf).await.unwrap();
            assert_eq!(&buf[..len], sdcp::PROBE);
            printer.send_to(reply.as_bytes(), from).await.unwrap();
            printer.send_to(reply.as_bytes(), from).await.unwrap();
        });
        let found = discover(target, Duration::from_millis(300)).await.unwrap();
        assert_eq!(
            found.len(),
            1,
            "a second reply from one address is the same printer"
        );
        assert_eq!(found[0].0, Ipv4Addr::LOCALHOST);
        assert_eq!(found[0].1.name.as_deref(), Some("resin-left"));
    }

    #[tokio::test]
    async fn finds_nothing_when_nobody_answers() {
        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let found = discover(silent.local_addr().unwrap(), Duration::from_millis(200))
            .await
            .unwrap();
        assert!(found.is_empty());
    }
}
