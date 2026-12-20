//! Stream connections (TCP and TLS): connect or accept, then frame what arrives
//! (`framing::StreamFramer`), answer pings, and write what the driver sends.
//!
//! An inbound connection is closed when it has been idle for `Limits::stream_idle`, and
//! any connection is closed when a message's header section takes longer than
//! `Limits::header_timeout` to arrive (slowloris). The driver refuses inbound
//! connections from untrusted sources and over its caps.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::Inbound;
use crate::framing::{Frame, StreamFramer};
use crate::{ConnId, Limits, Peer, Transport};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait after `accept` fails (out of file descriptors, say) before trying
/// again, instead of spinning.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// How a pumped connection is timed out.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timeouts {
    /// Close after this long without traffic (`None` for a connection the agent opened).
    pub idle: Option<Duration>,
    /// Close when a message's header section is still incomplete after this long.
    pub header: Duration,
}

/// Pumps one established stream until either side closes or a timeout fires.
pub(crate) async fn pump<S>(
    mut stream: S,
    peer: Peer,
    max: usize,
    timeouts: Timeouts,
    pinned: Option<Arc<AtomicBool>>,
    mut writes: mpsc::UnboundedReceiver<Bytes>,
    inbound: mpsc::Sender<Inbound>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut framer = StreamFramer::new(max);
    let mut buf = vec![0u8; 16 * 1024];
    let mut last_activity = Instant::now();
    let mut partial_since: Option<Instant> = None;
    let failed = loop {
        let idle_at = timeouts.idle.map(|d| last_activity + d);
        let header_at = partial_since.map(|t| t + timeouts.header);
        let deadline = [idle_at, header_at].into_iter().flatten().min();
        let sleep = async move {
            match deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            got = stream.read(&mut buf) => {
                let n = match got {
                    Ok(0) => break false,
                    Ok(n) => n,
                    Err(_) => break true,
                };
                last_activity = Instant::now();
                let ready = match framer.push(buf.get(..n).unwrap_or_default()) {
                    Ok(f) => f,
                    Err(e) => {
                        tracing::debug!(peer = %peer.addr, error = %e, "sip: closing a stream");
                        break true;
                    }
                };
                if !ready.is_empty() {
                    partial_since = None;
                }
                if framer.buffered() > 0 && partial_since.is_none() {
                    partial_since = Some(last_activity);
                }
                for frame in ready {
                    let bytes = match frame {
                        Frame::Message(m) => m,
                        Frame::Pong => Bytes::from_static(b"\r\n"),
                        Frame::Ping => {
                            if stream.write_all(b"\r\n").await.is_err() {
                                break;
                            }
                            continue;
                        }
                    };
                    if inbound.send(Inbound::Stream { peer: peer.clone(), bytes }).await.is_err() {
                        return;
                    }
                }
            }
            out = writes.recv() => {
                // `None`: the driver dropped the connection (Output::Close).
                let Some(bytes) = out else { break false };
                if stream.write_all(&bytes).await.is_err() {
                    break true;
                }
                last_activity = Instant::now();
            }
            () = sleep => {
                let now = Instant::now();
                let header_late = header_at.is_some_and(|t| t <= now);
                if !header_late && pinned.as_ref().is_some_and(|p| p.load(Ordering::Relaxed)) {
                    // Idle, but a call or registration still depends on it.
                    last_activity = now;
                    continue;
                }
                tracing::debug!(peer = %peer.addr, "sip: closing a stream (idle, or a header too slow)");
                break false;
            }
        }
    };
    let _ = stream.shutdown().await;
    let _ = inbound.send(Inbound::Closed { peer, failed }).await;
}

/// Connects (TCP, then TLS when `tls` is given) and pumps the stream.
pub(crate) async fn connect(
    peer: Peer,
    tls: Option<(
        Arc<rustls::ClientConfig>,
        rustls::pki_types::ServerName<'static>,
    )>,
    limits: Limits,
    writes: mpsc::UnboundedReceiver<Bytes>,
    inbound: mpsc::Sender<Inbound>,
) {
    let max = limits.max_stream_message;
    let timeouts = Timeouts {
        idle: None,
        header: limits.header_timeout,
    };
    let Ok(Ok(tcp)) = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(peer.addr)).await
    else {
        tracing::warn!(peer = %peer.addr, "sip: could not connect");
        let _ = inbound.send(Inbound::Closed { peer, failed: true }).await;
        return;
    };
    let _ = tcp.set_nodelay(true);
    let local = tcp.local_addr().ok();
    // The flow's own address, once it is usable (over TLS, verified).
    let up = |inbound: &mpsc::Sender<Inbound>, peer: &Peer| {
        let inbound = inbound.clone();
        let peer = peer.clone();
        async move {
            if let Some(local) = local {
                let _ = inbound.send(Inbound::Connected { peer, local }).await;
            }
        }
    };
    match tls {
        None => {
            up(&inbound, &peer).await;
            pump(tcp, peer, max, timeouts, None, writes, inbound).await;
        }
        Some((cfg, name)) => {
            let connector = tokio_rustls::TlsConnector::from(cfg);
            match tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(name, tcp)).await {
                Ok(Ok(stream)) => {
                    up(&inbound, &peer).await;
                    pump(stream, peer, max, timeouts, None, writes, inbound).await;
                }
                Ok(Err(e)) => {
                    tracing::warn!(peer = %peer.addr, error = %e, "sip: TLS handshake failed");
                    let _ = inbound.send(Inbound::Closed { peer, failed: true }).await;
                }
                Err(_) => {
                    tracing::warn!(peer = %peer.addr, "sip: TLS handshake timed out");
                    let _ = inbound.send(Inbound::Closed { peer, failed: true }).await;
                }
            }
        }
    }
}

/// Accepts connections on a TCP or TLS listener, handing each to the driver, which
/// may refuse it.
pub(crate) async fn accept(
    listener: TcpListener,
    transport: Transport,
    tls: Option<Arc<rustls::ServerConfig>>,
    limits: Limits,
    inbound: mpsc::Sender<Inbound>,
) {
    let timeouts = Timeouts {
        idle: Some(limits.stream_idle),
        header: limits.header_timeout,
    };
    let max = limits.max_stream_message;
    loop {
        let (sock, addr) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                tracing::warn!(error = %e, "sip: accept failed; backing off");
                tokio::time::sleep(ACCEPT_BACKOFF).await;
                continue;
            }
        };
        let _ = sock.set_nodelay(true);
        let inbound = inbound.clone();
        let tls = tls.clone();
        tokio::spawn(async move {
            let (tx, rx) = mpsc::unbounded_channel();
            let (reply, conn) =
                tokio::sync::oneshot::channel::<Option<(ConnId, Arc<AtomicBool>)>>();
            if inbound
                .send(Inbound::Accepted {
                    addr,
                    local: sock.local_addr().ok(),
                    transport,
                    writer: tx,
                    reply,
                })
                .await
                .is_err()
            {
                return;
            }
            // Refused: dropping the socket closes it.
            let Ok(Some((conn, pinned))) = conn.await else {
                return;
            };
            let mut peer = Peer::new(addr, transport);
            peer.conn = Some(conn);
            match tls {
                None => pump(sock, peer, max, timeouts, Some(pinned), rx, inbound).await,
                Some(cfg) => {
                    let acceptor = tokio_rustls::TlsAcceptor::from(cfg);
                    match tokio::time::timeout(CONNECT_TIMEOUT, acceptor.accept(sock)).await {
                        Ok(Ok(stream)) => {
                            pump(stream, peer, max, timeouts, Some(pinned), rx, inbound).await;
                        }
                        _ => {
                            let _ = inbound.send(Inbound::Closed { peer, failed: true }).await;
                        }
                    }
                }
            }
        });
    }
}
