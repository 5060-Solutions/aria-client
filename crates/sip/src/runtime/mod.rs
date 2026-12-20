//! The tokio runtime: binds the stack's listeners (UDP, TCP, TLS), opens stream
//! connections on demand (verifying TLS certificates), resolves next hops (RFC 3263,
//! `crate::resolver`), drives the stack's timers, and hands its events to the caller.
//!
//! Bind only the transports some account uses: a UDP listener on a host whose accounts
//! are all TLS only invites spoofed traffic (the stack drops it, but it still arrives).
//! Inbound TLS connections are never trusted (a TLS account trusts only the agent's own
//! verified connection to its server), so a TLS listener is needed only by a deployment
//! that adds client-certificate trust later.

mod tcp;
mod tls;
mod udp;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use bytes::Bytes;
use tokio::net::{TcpListener, UdpSocket};

use crate::resolver;
use tokio::sync::{mpsc, oneshot};

pub use tls::{TlsConfig, TrustRoots, os_seed};

use crate::{
    AccountConfig, AccountId, CallId, Command, ConnId, Output, Peer, SipError, SipEvent, SipStack,
    Transport, Uri,
};

/// What the I/O tasks tell the driver.
pub(crate) enum Inbound {
    Datagram {
        bytes: Vec<u8>,
        from: SocketAddr,
    },
    Stream {
        peer: Peer,
        bytes: Bytes,
    },
    Accepted {
        addr: SocketAddr,
        /// The connection's own local address (the listener's).
        local: Option<SocketAddr>,
        transport: Transport,
        writer: mpsc::UnboundedSender<Bytes>,
        /// `None`: refused (untrusted source, or over a connection cap). Otherwise the
        /// connection's id and its pin (set while a call or registration uses it).
        reply: oneshot::Sender<Option<(ConnId, Arc<AtomicBool>)>>,
    },
    Closed {
        peer: Peer,
        failed: bool,
    },
    /// An outgoing connection is up (TLS verified): its own local address.
    Connected {
        peer: Peer,
        local: SocketAddr,
    },
}

enum Ctl {
    Command(Command, oneshot::Sender<Result<(), SipError>>),
    Place {
        account: AccountId,
        target: Uri,
        sdp: String,
        headers: Vec<(String, String)>,
        reply: oneshot::Sender<Result<CallId, SipError>>,
    },
    AddAccount(
        Box<AccountConfig>,
        oneshot::Sender<Result<AccountId, SipError>>,
    ),
    RemoveAccount(AccountId),
    Drain(oneshot::Sender<()>),
    ReloadTls(Box<TlsConfig>),
}

struct Conn {
    writer: mpsc::UnboundedSender<Bytes>,
    /// For a connection the peer opened: its address.
    inbound: Option<std::net::IpAddr>,
    /// For a connection the peer opened: kept from the idle timeout while set.
    pinned: Option<Arc<AtomicBool>>,
    /// For a connection the agent opened, once it is up: its own local address.
    local: Option<SocketAddr>,
}

/// The runtime: call [`SipRuntime::run`] (spawn it) after [`SipRuntime::bind`].
pub struct SipRuntime {
    stack: SipStack,
    tls: TlsConfig,
    client_tls: Arc<rustls::ClientConfig>,
    udp: Option<Arc<UdpSocket>>,
    tcp: Option<TcpListener>,
    tls_listener: Option<(TcpListener, Arc<rustls::ServerConfig>)>,
    ctl: mpsc::Receiver<Ctl>,
    events: mpsc::Sender<SipEvent>,
    inbound_tx: mpsc::Sender<Inbound>,
    inbound: mpsc::Receiver<Inbound>,
    conns: HashMap<ConnId, Conn>,
    /// Reusable connections by (address, transport, verified TLS name).
    flows: HashMap<(SocketAddr, Transport, Option<String>), ConnId>,
    /// Accounts with their own roots (`AccountConfig::tls_roots`), by the registrar or
    /// proxy they verify (address, TLS name): TLS connections there use those roots.
    trust: HashMap<(SocketAddr, String), Trust>,
    /// Connections to close once their removed account has unregistered.
    closing: Vec<(AccountId, (SocketAddr, String))>,
    next_conn: u64,
}

/// Which roots verify one next hop, and the accounts that use it.
struct Trust {
    roots: Option<TrustRoots>,
    client: Option<Arc<rustls::ClientConfig>>,
    accounts: Vec<AccountId>,
}

/// A handle to a running [`SipRuntime`]. Cheap to clone.
#[derive(Clone)]
pub struct SipHandle {
    ctl: mpsc::Sender<Ctl>,
}

const EVENT_QUEUE: usize = 1024;

impl SipRuntime {
    /// Binds the stack's listeners. The TLS listener is bound only when `tls` has a
    /// server identity. Returns the runtime, its event stream and a handle.
    ///
    /// # Errors
    /// [`SipError::Io`] when a socket cannot be bound, [`SipError::Tls`] for a bad TLS
    /// configuration.
    pub async fn bind(
        mut stack: SipStack,
        tls: TlsConfig,
    ) -> Result<(Self, mpsc::Receiver<SipEvent>, SipHandle), SipError> {
        let io = |e: std::io::Error| SipError::Io(e.to_string());
        // A REGISTER over a stream waits for its connection, so it can advertise the
        // flow's own address.
        stack.set_connect_first(true);
        let client_tls = tls.client()?;
        let server_tls = tls.server()?;
        let mut udp = None;
        let mut tcp = None;
        let mut tls_listener = None;
        for l in stack.config().local.clone() {
            match l.transport {
                Transport::Udp => {
                    let s = UdpSocket::bind(l.addr).await.map_err(io)?;
                    stack.set_listener(Transport::Udp, s.local_addr().map_err(io)?);
                    udp = Some(Arc::new(s));
                }
                Transport::Tcp => {
                    let s = TcpListener::bind(l.addr).await.map_err(io)?;
                    stack.set_listener(Transport::Tcp, s.local_addr().map_err(io)?);
                    tcp = Some(s);
                }
                Transport::Tls => {
                    if let Some(cfg) = &server_tls {
                        let s = TcpListener::bind(l.addr).await.map_err(io)?;
                        stack.set_listener(Transport::Tls, s.local_addr().map_err(io)?);
                        tls_listener = Some((s, Arc::clone(cfg)));
                    } else {
                        tracing::info!(
                            "sip: no TLS identity, so no TLS listener (outgoing TLS still works)"
                        );
                    }
                }
            }
        }
        let (ctl_tx, ctl) = mpsc::channel(256);
        let (events, events_rx) = mpsc::channel(EVENT_QUEUE);
        let (inbound_tx, inbound) = mpsc::channel(4096);
        Ok((
            Self {
                stack,
                tls,
                client_tls,
                udp,
                tcp,
                tls_listener,
                ctl,
                events,
                inbound_tx,
                inbound,
                conns: HashMap::new(),
                flows: HashMap::new(),
                trust: HashMap::new(),
                closing: Vec::new(),
                next_conn: 1,
            },
            events_rx,
            SipHandle { ctl: ctl_tx },
        ))
    }

    /// The bound address for `transport`.
    #[must_use]
    pub fn local_addr(&self, transport: Transport) -> Option<SocketAddr> {
        self.stack
            .config()
            .local
            .iter()
            .find(|l| l.transport == transport)
            .map(|l| l.addr)
    }

    /// Runs until every [`SipHandle`] is dropped.
    pub async fn run(mut self) {
        let limits = self.stack.config().limits.clone();
        if let Some(sock) = &self.udp {
            tokio::spawn(udp::receive(
                Arc::clone(sock),
                limits.max_datagram,
                self.inbound_tx.clone(),
            ));
        }
        if let Some(l) = self.tcp.take() {
            tokio::spawn(tcp::accept(
                l,
                Transport::Tcp,
                None,
                limits.clone(),
                self.inbound_tx.clone(),
            ));
        }
        if let Some((l, cfg)) = self.tls_listener.take() {
            tokio::spawn(tcp::accept(
                l,
                Transport::Tls,
                Some(cfg),
                limits.clone(),
                self.inbound_tx.clone(),
            ));
        }
        loop {
            let deadline = self.stack.next_deadline();
            let sleep = async move {
                match deadline {
                    Some(d) => tokio::time::sleep_until(tokio::time::Instant::from_std(d)).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                ctl = self.ctl.recv() => {
                    let Some(ctl) = ctl else { break };
                    self.control(ctl).await;
                }
                Some(inbound) = self.inbound.recv() => self.on_inbound(inbound).await,
                () = sleep => {
                    let out = self.stack.on_timer(Instant::now());
                    self.process(out).await;
                }
            }
        }
    }

    async fn control(&mut self, ctl: Ctl) {
        let now = Instant::now();
        match ctl {
            Ctl::Command(cmd, reply) => {
                let res = self.stack.command(cmd, now);
                match res {
                    Ok(out) => {
                        let _ = reply.send(Ok(()));
                        self.process(out).await;
                    }
                    Err(e) => {
                        let _ = reply.send(Err(e));
                    }
                }
            }
            Ctl::Place {
                account,
                target,
                sdp,
                headers,
                reply,
            } => match self.stack.place_call(account, &target, &sdp, &headers, now) {
                Ok((call, out)) => {
                    let _ = reply.send(Ok(call));
                    self.process(out).await;
                }
                Err(e) => {
                    let _ = reply.send(Err(e));
                }
            },
            Ctl::AddAccount(acct, reply) => {
                let key = trust_key(&acct);
                let roots = acct.tls_roots.clone();
                let checked = match &key {
                    Some(key) => self.check_trust(key, roots.as_ref()),
                    // Roots with nothing to verify are a configuration error, never
                    // silently unused.
                    None if roots.is_some() => Err(SipError::Tls(
                        "TLS roots for an account that is not on TLS".to_owned(),
                    )),
                    None => Ok(()),
                };
                if let Err(e) = checked {
                    let _ = reply.send(Err(e));
                    return;
                }
                let (id, out) = self.stack.add_account(*acct, now);
                if let Some(key) = key {
                    self.add_trust(key, roots, id);
                }
                self.process(out).await;
                let _ = reply.send(Ok(id));
            }
            Ctl::RemoveAccount(id) => {
                let mut gone = Vec::new();
                self.trust.retain(|key, t| {
                    t.accounts.retain(|a| *a != id);
                    if t.accounts.is_empty() && t.roots.is_some() {
                        gone.push(key.clone());
                    }
                    !t.accounts.is_empty()
                });
                // A connection verified with roots nobody uses any more is closed once
                // the account has unregistered over it, so no later account reuses it.
                self.closing.extend(gone.into_iter().map(|k| (id, k)));
                let out = self.stack.remove_account(id, now);
                self.process(out).await;
            }
            Ctl::Drain(reply) => {
                let out = self.stack.drain(now);
                self.process(out).await;
                let _ = reply.send(());
            }
            Ctl::ReloadTls(tls) => match tls.client() {
                Ok(cfg) => {
                    self.client_tls = cfg;
                    self.tls = *tls;
                    tracing::info!("sip: TLS configuration reloaded (new connections)");
                }
                Err(e) => tracing::warn!(error = %e, "sip: TLS reload refused"),
            },
        }
    }

    async fn on_inbound(&mut self, inbound: Inbound) {
        let now = Instant::now();
        let out = match inbound {
            Inbound::Datagram { bytes, from } => {
                self.stack
                    .on_datagram(&bytes, Peer::new(from, Transport::Udp), now)
            }
            Inbound::Stream { peer, bytes } => self.stack.on_datagram(&bytes, peer, now),
            Inbound::Accepted {
                addr,
                local,
                transport,
                writer,
                reply,
            } => {
                let limits = &self.stack.config().limits;
                let ip = addr.ip();
                let from_ip = self
                    .conns
                    .values()
                    .filter(|c| c.inbound == Some(ip))
                    .count();
                if self.conns.len() >= limits.max_connections
                    || from_ip >= limits.max_connections_per_source
                    || !self.stack.accepts_stream_from(ip, transport)
                {
                    tracing::debug!(peer = %addr, "sip: inbound connection refused");
                    let _ = reply.send(None);
                    return;
                }
                let conn = ConnId(self.next_conn);
                self.next_conn += 1;
                let pinned = Arc::new(AtomicBool::new(false));
                self.conns.insert(
                    conn,
                    Conn {
                        writer,
                        inbound: Some(ip),
                        pinned: Some(Arc::clone(&pinned)),
                        // Known at once: a later `Connect` for this flow is answered
                        // from it, never left waiting for a `Connected` that only an
                        // outgoing connection sends.
                        local,
                    },
                );
                self.flows.insert((addr, transport, None), conn);
                let _ = reply.send(Some((conn, pinned)));
                return;
            }
            Inbound::Connected { peer, local } => {
                let Some(c) = peer.conn.and_then(|c| self.conns.get_mut(&c)) else {
                    return;
                };
                c.local = Some(local);
                self.stack.on_connected(&peer, local, now)
            }
            Inbound::Closed { peer, failed } => {
                if let Some(conn) = peer.conn {
                    self.conns.remove(&conn);
                    self.flows.retain(|_, c| *c != conn);
                }
                let mut out = if failed {
                    self.stack.on_transport_error(&peer, now)
                } else {
                    Vec::new()
                };
                // A registration whose flow this was registers again over a new one.
                out.extend(self.stack.on_connection_closed(&peer, now));
                out
            }
        };
        self.process(out).await;
    }

    async fn process(&mut self, out: Vec<Output>) {
        self.process_outputs(out).await;
        // Keep connections a call or registration still depends on from idling out.
        let used = self.stack.conns_in_use();
        for (id, c) in &self.conns {
            if let Some(pin) = &c.pinned {
                pin.store(used.contains(id), Ordering::Relaxed);
            }
        }
    }

    async fn process_outputs(&mut self, out: Vec<Output>) {
        for o in out {
            match o {
                Output::Send { to, bytes } => self.send(to, bytes).await,
                Output::Event(e) => {
                    if let SipEvent::Unregistered { account } = &e {
                        self.close_trusted(*account);
                    }
                    if self.events.send(e).await.is_err() {
                        tracing::debug!("sip: nobody is listening for events");
                    }
                }
                Output::Keepalive { to, bytes } => {
                    if to.conn.is_some_and(|c| !self.conns.contains_key(&c)) {
                        // A keepalive for a flow that has closed proves nothing on
                        // another connection: the flow is reported lost instead.
                        let out = self.stack.on_connection_closed(&to, Instant::now());
                        Box::pin(self.process(out)).await;
                    } else {
                        self.send(to, bytes).await;
                    }
                }
                Output::Connect { to } => self.connect(&to).await,
                Output::Close { conn } => {
                    // Dropping the writer ends the connection's task, which closes it.
                    self.conns.remove(&conn);
                    self.flows.retain(|_, c| *c != conn);
                }
            }
        }
    }

    async fn send(&mut self, to: Peer, bytes: Bytes) {
        match to.transport {
            Transport::Udp => {
                if let Some(sock) = &self.udp
                    && let Err(e) = sock.send_to(&bytes, to.addr).await
                {
                    tracing::debug!(peer = %to.addr, error = %e, "sip: udp send failed");
                }
            }
            Transport::Tcp | Transport::Tls => {
                if let Some(gone) = to.conn.filter(|c| !self.conns.contains_key(c)) {
                    // Addressed to a connection that has closed. A request or response
                    // goes over the account's current flow (or a new connection to its
                    // next hop); with no account to send it to, its transaction fails
                    // and the stack reports it. Never the peer's source port.
                    let now = Instant::now();
                    let mut dead = to.clone();
                    dead.conn = Some(gone);
                    let mut out = self.stack.on_connection_closed(&dead, now);
                    match self.stack.retarget(&dead) {
                        Some(next) => out.push(Output::Send { to: next, bytes }),
                        None => out.extend(self.stack.on_transport_error(&dead, now)),
                    }
                    Box::pin(self.process(out)).await;
                    return;
                }
                let conn = to.conn.or_else(|| {
                    let name = (to.transport == Transport::Tls)
                        .then(|| to.server_name.clone())
                        .flatten();
                    self.flows.get(&(to.addr, to.transport, name)).copied()
                });
                let bytes = match conn.and_then(|c| self.conns.get(&c)) {
                    Some(c) => match c.writer.send(bytes) {
                        Ok(()) => return,
                        Err(mpsc::error::SendError(bytes)) => bytes,
                    },
                    None => bytes,
                };
                self.open(&to, Some(bytes));
            }
        }
    }

    /// The client configuration for a TLS connection to `to`: the roots of the
    /// accounts that verify it, else the runtime's.
    fn client_for(&self, to: &Peer) -> Arc<rustls::ClientConfig> {
        to.server_name
            .as_ref()
            .and_then(|name| self.trust.get(&(to.addr, name.clone())))
            .and_then(|t| t.client.clone())
            .unwrap_or_else(|| Arc::clone(&self.client_tls))
    }

    /// Accounts sharing a next hop share its connection, so they must trust it
    /// alike: a second account with other roots is refused, never mixed in.
    fn check_trust(
        &self,
        key: &(SocketAddr, String),
        roots: Option<&TrustRoots>,
    ) -> Result<(), SipError> {
        if let Some(roots) = roots {
            roots.client()?;
        }
        match self.trust.get(key) {
            Some(t) if t.roots.as_ref() != roots => Err(SipError::Tls(format!(
                "{} is already verified with other TLS roots by another account",
                key.1
            ))),
            _ => Ok(()),
        }
    }

    fn add_trust(&mut self, key: (SocketAddr, String), roots: Option<TrustRoots>, id: AccountId) {
        let client = roots.as_ref().and_then(|r| r.client().ok());
        self.trust
            .entry(key)
            .or_insert(Trust {
                roots,
                client,
                accounts: Vec::new(),
            })
            .accounts
            .push(id);
    }

    /// Answers [`Output::Connect`]: the flow to `to` when it is up already, else a new
    /// connection (reported when it is up, or failed).
    async fn connect(&mut self, to: &Peer) {
        let name = (to.transport == Transport::Tls)
            .then(|| to.server_name.clone())
            .flatten();
        match self.flows.get(&(to.addr, to.transport, name)).copied() {
            Some(conn) => {
                // Up already: report it now. Still connecting: `Connected` will.
                if let Some(local) = self.conns.get(&conn).and_then(|c| c.local) {
                    let mut peer = to.clone();
                    peer.conn = Some(conn);
                    let out = self.stack.on_connected(&peer, local, Instant::now());
                    Box::pin(self.process(out)).await;
                }
            }
            None => self.open(to, None),
        }
    }

    /// Closes the connections only `account`'s own roots verified (it is gone).
    fn close_trusted(&mut self, account: AccountId) {
        let (now, later): (Vec<_>, Vec<_>) =
            self.closing.drain(..).partition(|(a, _)| *a == account);
        self.closing = later;
        for (_, (addr, name)) in now {
            // Unless another account took the same next hop with the same roots since.
            if self.trust.contains_key(&(addr, name.clone())) {
                continue;
            }
            if let Some(conn) = self.flows.remove(&(addr, Transport::Tls, Some(name))) {
                self.conns.remove(&conn);
            }
        }
    }

    /// Opens an outgoing stream and queues `first` on it.
    fn open(&mut self, to: &Peer, first: Option<Bytes>) {
        if self.conns.len() >= self.stack.config().limits.max_connections {
            tracing::warn!(peer = %to.addr, "sip: connection limit reached");
            let out = self.stack.on_transport_error(to, Instant::now());
            let events = self.events.clone();
            tokio::spawn(async move {
                for o in out {
                    if let Output::Event(e) = o {
                        let _ = events.send(e).await;
                    }
                }
            });
            return;
        }
        let conn = ConnId(self.next_conn);
        self.next_conn += 1;
        let (writer, queued) = mpsc::unbounded_channel();
        if let Some(first) = first {
            let _ = writer.send(first);
        }
        let mut peer = Peer::new(to.addr, to.transport);
        peer.conn = Some(conn);
        peer.server_name.clone_from(&to.server_name);
        let tls = if to.transport == Transport::Tls {
            if let Some(name) = tls::server_name(to.server_name.as_deref(), to.addr) {
                Some((self.client_for(to), name))
            } else {
                tracing::warn!(peer = %to.addr, "sip: bad TLS server name");
                let out = self.stack.on_transport_error(&peer, Instant::now());
                let events = self.events.clone();
                tokio::spawn(async move {
                    for o in out {
                        if let Output::Event(e) = o {
                            let _ = events.send(e).await;
                        }
                    }
                });
                return;
            }
        } else {
            None
        };
        self.conns.insert(
            conn,
            Conn {
                writer,
                inbound: None,
                pinned: None,
                local: None,
            },
        );
        let name = (to.transport == Transport::Tls)
            .then(|| to.server_name.clone())
            .flatten();
        self.flows.insert((to.addr, to.transport, name), conn);
        let limits = self.stack.config().limits.clone();
        tokio::spawn(tcp::connect(
            peer,
            tls,
            limits,
            queued,
            self.inbound_tx.clone(),
        ));
    }
}

/// The next hop an account verifies over TLS: its address and certificate name.
fn trust_key(acct: &AccountConfig) -> Option<(SocketAddr, String)> {
    if acct.effective_transport() != Transport::Tls {
        return None;
    }
    let uri = acct.next_hop_uri();
    let addr = acct.next_hop.or_else(|| {
        uri.ip()
            .map(|ip| SocketAddr::new(ip, uri.port.unwrap_or(5061)))
    })?;
    Some((addr, acct.tls_name()))
}

impl SipHandle {
    async fn ask<T>(&self, make: impl FnOnce(oneshot::Sender<T>) -> Ctl) -> Result<T, SipError> {
        let (tx, rx) = oneshot::channel();
        self.ctl
            .send(make(tx))
            .await
            .map_err(|_| SipError::Closed)?;
        rx.await.map_err(|_| SipError::Closed)
    }

    /// Runs a command.
    ///
    /// # Errors
    /// The stack's refusal, or [`SipError::Closed`].
    pub async fn command(&self, cmd: Command) -> Result<(), SipError> {
        self.ask(|tx| Ctl::Command(cmd, tx)).await?
    }

    /// Places a call and returns its id.
    ///
    /// # Errors
    /// The stack's refusal, or [`SipError::Closed`].
    pub async fn place_call(
        &self,
        account: AccountId,
        target: Uri,
        sdp: String,
        headers: Vec<(String, String)>,
    ) -> Result<CallId, SipError> {
        self.ask(|reply| Ctl::Place {
            account,
            target,
            sdp,
            headers,
            reply,
        })
        .await?
    }

    /// Adds an account, resolving its next hop first (RFC 3263) when needed. An account
    /// with its own `tls_roots` verifies its next hop with those alone.
    ///
    /// # Errors
    /// [`SipError::Resolve`] when the next hop does not resolve; [`SipError::Tls`]
    /// when another account already verifies the same next hop with other roots (they
    /// would share one connection); or [`SipError::Closed`].
    pub async fn add_account(&self, mut acct: AccountConfig) -> Result<AccountId, SipError> {
        if acct.next_hop.is_none() {
            let uri = acct.next_hop_uri().clone();
            if uri.ip().is_none() {
                let transport = acct.effective_transport();
                let port = resolver::uri_port(uri.port, transport.param());
                let addr = resolver::resolve_sip_target(&uri.host, port, transport.param())
                    .await
                    .ok_or_else(|| SipError::Resolve(uri.host.clone()))?;
                acct.next_hop = Some(addr);
            }
        }
        self.ask(|tx| Ctl::AddAccount(Box::new(acct), tx)).await?
    }

    /// Unregisters and removes an account.
    ///
    /// # Errors
    /// [`SipError::Closed`].
    pub async fn remove_account(&self, id: AccountId) -> Result<(), SipError> {
        self.ctl
            .send(Ctl::RemoveAccount(id))
            .await
            .map_err(|_| SipError::Closed)
    }

    /// Graceful drain: unregister everything, 503 new INVITEs.
    pub async fn drain(&self) {
        let _ = self.ask(Ctl::Drain).await;
    }

    /// New TLS roots or identity, for connections made from now on.
    pub fn reload_tls(&self, tls: TlsConfig) {
        if self.ctl.try_send(Ctl::ReloadTls(Box::new(tls))).is_err() {
            tracing::warn!("sip: TLS reload not delivered");
        }
    }
}
