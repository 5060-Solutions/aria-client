//! The UDP listener: one socket, a receive task feeding the driver.

use std::sync::Arc;

use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use super::Inbound;

/// Receives datagrams until the driver goes away. Datagrams over `max` are cut by the
/// buffer and then refused by the stack's size check (the buffer is one byte larger).
pub(crate) async fn receive(socket: Arc<UdpSocket>, max: usize, tx: mpsc::Sender<Inbound>) {
    let mut buf = vec![0u8; max + 1];
    loop {
        match socket.recv_from(&mut buf).await {
            Ok((n, from)) => {
                let bytes = buf.get(..n).unwrap_or_default().to_vec();
                if tx.send(Inbound::Datagram { bytes, from }).await.is_err() {
                    return;
                }
            }
            Err(e) => {
                // ICMP port unreachable surfaces here on some systems: not fatal.
                tracing::debug!(error = %e, "sip: udp receive error");
            }
        }
    }
}
