//! A virtual-clock harness over the sans-IO stack, and the golden-trace runner (feature
//! `testing`). For this crate's tests and for the voice service's and simulator's.
//!
//! Messages are written with `\n` line ends and converted to CRLF; a
//! `Content-Length: *` line is replaced by the body's length. Helpers never panic:
//! lookups return `Option`, and a missing message comes back as an empty string the
//! test's own assertion then reports.

use std::fmt::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use crate::{
    AccountConfig, AccountId, CallId, Command, InviteInfo, Limits, Listener, Output, Peer, Secret,
    SipError, SipEvent, SipStack, StackConfig, Transport, Uri,
};

/// The PBX the harness registers to.
pub const PBX: &str = "203.0.113.5:5060";
/// The agent's address.
pub const LOCAL_IP: &str = "192.0.2.10";
/// The test account's password.
pub const PASSWORD: &str = "s3cr3t-pa55";

/// Parses an address; `0.0.0.0:0` if it does not parse.
#[must_use]
pub fn sock(s: &str) -> SocketAddr {
    s.parse()
        .unwrap_or_else(|_| SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
}

/// A UDP peer.
#[must_use]
pub fn udp(s: &str) -> Peer {
    Peer::new(sock(s), Transport::Udp)
}

/// The PBX over UDP.
#[must_use]
pub fn pbx() -> Peer {
    udp(PBX)
}

/// The PBX over TCP.
#[must_use]
pub fn tcp_peer() -> Peer {
    Peer::new(sock(PBX), Transport::Tcp)
}

/// The agent's own verified TLS connection to the PBX (as the runtime reports it).
#[must_use]
pub fn tls_peer() -> Peer {
    Peer {
        addr: sock(PBX),
        transport: Transport::Tls,
        conn: Some(crate::ConnId(1)),
        server_name: Some("pbx.example.com".to_owned()),
    }
}

/// UDP and TCP on 192.0.2.10:5070, TLS on 5071.
#[must_use]
pub fn listeners() -> Vec<Listener> {
    vec![
        Listener {
            transport: Transport::Udp,
            addr: sock("192.0.2.10:5070"),
        },
        Listener {
            transport: Transport::Tcp,
            addr: sock("192.0.2.10:5070"),
        },
        Listener {
            transport: Transport::Tls,
            addr: sock("192.0.2.10:5071"),
        },
    ]
}

/// The harness's stack configuration.
#[must_use]
pub fn config(limits: Limits) -> StackConfig {
    let mut cfg = StackConfig::new("Regular/test", listeners());
    cfg.limits = limits;
    cfg
}

/// Extension `user` on `sip:pbx.example.com`, reached at [`PBX`] over UDP.
#[must_use]
pub fn account(user: &str) -> AccountConfig {
    AccountConfig {
        venue: "beckon".to_owned(),
        registrar: Uri::sip("pbx.example.com"),
        user: user.to_owned(),
        password: Secret::new(PASSWORD),
        transport: Transport::Udp,
        outbound_proxy: None,
        expires: 600,
        trusted_sources: Vec::new(),
        next_hop: Some(sock(PBX)),
        server_name: None,
        pbx: crate::PbxKind::Generic,
        tls_roots: None,
    }
}

/// `\n` to CRLF, and `Content-Length: *` filled in.
#[must_use]
pub fn wire(msg: &str) -> Vec<u8> {
    let msg = msg.trim_start_matches('\n').replace("\r\n", "\n");
    let (head, body) = msg.split_once("\n\n").unwrap_or((msg.as_str(), ""));
    let body = body.replace('\n', "\r\n");
    let mut out = String::new();
    for line in head.lines() {
        if line.eq_ignore_ascii_case("Content-Length: *") {
            let _ = write!(out, "Content-Length: {}", body.len());
        } else {
            out.push_str(line);
        }
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out.push_str(&body);
    out.into_bytes()
}

/// A stack on a virtual clock that keeps everything it output.
pub struct Harness {
    /// The stack.
    pub stack: SipStack,
    /// The virtual now.
    pub now: Instant,
    /// When the harness started.
    pub t0: Instant,
    /// Every output so far.
    pub log: Vec<Output>,
}

impl Default for Harness {
    fn default() -> Self {
        Self::new()
    }
}

impl Harness {
    /// Default limits.
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(Limits::default())
    }

    /// Custom limits.
    #[must_use]
    pub fn with_limits(limits: Limits) -> Self {
        Self::with_config(config(limits))
    }

    /// A custom configuration.
    #[must_use]
    pub fn with_config(cfg: StackConfig) -> Self {
        let t0 = Instant::now();
        Self {
            stack: SipStack::new(cfg, [7; 32]),
            now: t0,
            t0,
            log: Vec::new(),
        }
    }

    fn keep(&mut self, out: Vec<Output>) -> Vec<Output> {
        self.log.extend(out.iter().cloned());
        out
    }

    /// Adds an account.
    pub fn add(&mut self, acct: AccountConfig) -> (AccountId, Vec<Output>) {
        let (id, out) = self.stack.add_account(acct, self.now);
        (id, self.keep(out))
    }

    /// Feeds a message from `peer`.
    pub fn recv_on(&mut self, peer: Peer, msg: &str) -> Vec<Output> {
        let out = self.stack.on_datagram(&wire(msg), peer, self.now);
        self.keep(out)
    }

    /// Feeds a message from the PBX over UDP.
    pub fn recv(&mut self, msg: &str) -> Vec<Output> {
        self.recv_on(pbx(), msg)
    }

    /// Feeds raw bytes.
    pub fn recv_raw(&mut self, bytes: &[u8], peer: Peer) -> Vec<Output> {
        let out = self.stack.on_datagram(bytes, peer, self.now);
        self.keep(out)
    }

    /// Runs a command.
    ///
    /// # Errors
    /// The stack's refusal.
    pub fn cmd(&mut self, cmd: Command) -> Result<Vec<Output>, SipError> {
        let out = self.stack.command(cmd, self.now)?;
        Ok(self.keep(out))
    }

    /// Advances the clock by `ms`, firing every deadline on the way, in order.
    pub fn advance(&mut self, ms: u64) -> Vec<Output> {
        let target = self.now + Duration::from_millis(ms);
        let mut out = Vec::new();
        for _ in 0..1_000_000 {
            let Some(deadline) = self.stack.next_deadline() else {
                break;
            };
            if deadline > target {
                break;
            }
            self.now = deadline.max(self.now);
            let fired = self.stack.on_timer(self.now);
            let idle = fired.is_empty() && self.stack.next_deadline() == Some(deadline);
            out.extend(fired);
            if idle {
                // A deadline that fires nothing and does not move would spin.
                break;
            }
        }
        self.now = target;
        out.extend(self.stack.on_timer(self.now));
        self.keep(out)
    }

    /// Drains the stack.
    pub fn drain(&mut self) -> Vec<Output> {
        let out = self.stack.drain(self.now);
        self.keep(out)
    }

    /// Adds an account and answers its first REGISTER with 200.
    pub fn registered(&mut self, acct: AccountConfig) -> AccountId {
        let (id, out) = self.add(acct);
        let reg = only_request(&out, "REGISTER");
        self.recv(&reply(&reg, 200, "OK", &[("Expires", "600")], ""));
        id
    }

    /// Every event so far.
    #[must_use]
    pub fn log_events(&self) -> Vec<SipEvent> {
        events(&self.log)
    }

    /// The most recent call the stack dialled ([`SipEvent::Dialing`]).
    #[must_use]
    pub fn last_call(&self) -> Option<CallId> {
        self.log.iter().rev().find_map(|o| match o {
            Output::Event(SipEvent::Dialing { call, .. }) => Some(*call),
            _ => None,
        })
    }
}

/// The sends among outputs, as text.
#[must_use]
pub fn sent(out: &[Output]) -> Vec<(Peer, String)> {
    out.iter()
        .filter_map(|o| match o {
            Output::Send { to, bytes } | Output::Keepalive { to, bytes } => {
                Some((to.clone(), String::from_utf8_lossy(bytes).into_owned()))
            }
            Output::Event(_) | Output::Close { .. } | Output::Connect { .. } => None,
        })
        .collect()
}

/// The events among outputs.
#[must_use]
pub fn events(out: &[Output]) -> Vec<SipEvent> {
    out.iter()
        .filter_map(|o| match o {
            Output::Event(e) => Some(e.clone()),
            Output::Send { .. }
            | Output::Keepalive { .. }
            | Output::Close { .. }
            | Output::Connect { .. } => None,
        })
        .collect()
}

/// A request's method (the first word).
#[must_use]
pub fn method(msg: &str) -> &str {
    msg.split(' ').next().unwrap_or("")
}

/// A response's status.
#[must_use]
pub fn status(msg: &str) -> Option<u16> {
    msg.lines()
        .next()?
        .strip_prefix("SIP/2.0 ")?
        .get(..3)?
        .parse()
        .ok()
}

/// The sent requests of method `m`.
#[must_use]
pub fn requests(out: &[Output], m: &str) -> Vec<String> {
    sent(out)
        .into_iter()
        .map(|(_, s)| s)
        .filter(|s| method(s) == m && status(s).is_none())
        .collect()
}

/// The one sent request of method `m`, or a description of what was sent instead.
#[must_use]
pub fn only_request(out: &[Output], m: &str) -> String {
    let all = requests(out, m);
    if all.len() == 1 {
        return all.into_iter().next().unwrap_or_default();
    }
    format!("<expected one {m}, got {}: {:?}>", all.len(), sent(out))
}

/// The sent responses.
#[must_use]
pub fn responses(out: &[Output]) -> Vec<String> {
    sent(out)
        .into_iter()
        .map(|(_, s)| s)
        .filter(|s| s.starts_with("SIP/2.0 "))
        .collect()
}

/// The statuses of the sent responses.
#[must_use]
pub fn statuses(out: &[Output]) -> Vec<u16> {
    responses(out).iter().filter_map(|r| status(r)).collect()
}

/// Every value of header `name` (case-insensitive).
#[must_use]
pub fn headers(msg: &str, name: &str) -> Vec<String> {
    let head = msg.split("\r\n\r\n").next().unwrap_or(msg);
    head.lines()
        .skip(1)
        .filter_map(|l| {
            let (n, v) = l.split_once(':')?;
            n.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_owned())
        })
        .collect()
}

/// The first value of header `name`.
#[must_use]
pub fn header(msg: &str, name: &str) -> Option<String> {
    headers(msg, name).into_iter().next()
}

/// The body.
#[must_use]
pub fn body(msg: &str) -> &str {
    msg.split_once("\r\n\r\n").map_or("", |(_, b)| b)
}

/// A response from the far end to `req`: its Via headers, From, To (with a tag added
/// unless it has one, or the status is 100), Call-ID and `CSeq`, then `extra`, then an
/// SDP `body` if not empty.
#[must_use]
pub fn reply(req: &str, code: u16, reason: &str, extra: &[(&str, &str)], body: &str) -> String {
    let mut out = format!("SIP/2.0 {code} {reason}\n");
    for v in headers(req, "Via") {
        let _ = writeln!(out, "Via: {v}");
    }
    let _ = writeln!(out, "From: {}", header(req, "From").unwrap_or_default());
    let to = header(req, "To").unwrap_or_default();
    if to.contains(";tag=") || code == 100 {
        let _ = writeln!(out, "To: {to}");
    } else {
        let _ = writeln!(out, "To: {to};tag=far{}", code / 100);
    }
    let _ = writeln!(
        out,
        "Call-ID: {}",
        header(req, "Call-ID").unwrap_or_default()
    );
    let _ = writeln!(out, "CSeq: {}", header(req, "CSeq").unwrap_or_default());
    for (n, v) in extra {
        let _ = writeln!(out, "{n}: {v}");
    }
    if !body.is_empty() {
        out.push_str("Content-Type: application/sdp\n");
    }
    out.push_str("Content-Length: *\n\n");
    out.push_str(body);
    out
}

/// An offer with Opus, PCMU, PCMA and telephone-event.
pub const OFFER: &str = "v=0
o=pbx 1 1 IN IP4 203.0.113.5
s=-
c=IN IP4 203.0.113.5
t=0 0
m=audio 12000 RTP/AVP 111 0 8 101
a=rtpmap:111 opus/48000/2
a=rtpmap:0 PCMU/8000
a=rtpmap:8 PCMA/8000
a=rtpmap:101 telephone-event/8000
a=fmtp:101 0-16
a=sendrecv
";

/// The agent's answer.
pub const ANSWER: &str = "v=0
o=aria 1 1 IN IP4 192.0.2.10
s=-
c=IN IP4 192.0.2.10
t=0 0
m=audio 32000 RTP/AVP 111 101
a=rtpmap:111 opus/48000/2
a=rtpmap:101 telephone-event/8000
a=sendrecv
";

/// An INVITE from the PBX to `contact_user`, with `extra` header lines.
#[must_use]
pub fn invite_to(contact_user: &str, extra: &str, sdp: &str) -> String {
    format!(
        "INVITE sip:{contact_user}@192.0.2.10:5070;transport=udp SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;branch=z9hG4bK-pbx-inv-1;rport
Max-Forwards: 70
From: \"Sarah Chen\" <sip:+15551230001@pbx.example.com>;tag=pbxtag1
To: <sip:1099@pbx.example.com>
Call-ID: call-from-pbx-1@203.0.113.5
CSeq: 101 INVITE
Contact: <sip:pbx@203.0.113.5:5060>
Allow: INVITE, ACK, CANCEL, BYE, OPTIONS, REFER, NOTIFY, INFO, UPDATE
Supported: replaces, timer
{extra}Content-Type: application/sdp
Content-Length: *

{sdp}"
    )
}

/// The user part of a REGISTER's Contact.
#[must_use]
pub fn contact_user(register: &str) -> Option<String> {
    let contact = header(register, "Contact")?;
    let start = contact.find("sip:").or_else(|| contact.find("sips:"))?;
    let rest = contact.get(start..)?.split_once(':')?.1;
    Some(rest.split('@').next()?.to_owned())
}

/// Registers `acct` and returns it with its contact user.
pub fn registered_user(h: &mut Harness, acct: AccountConfig) -> Option<(AccountId, String)> {
    let (id, out) = h.add(acct);
    let reg = only_request(&out, "REGISTER");
    h.recv(&reply(&reg, 200, "OK", &[("Expires", "600")], ""));
    Some((id, contact_user(&reg)?))
}

/// The first `Incoming` event.
#[must_use]
pub fn incoming(out: &[Output]) -> Option<(CallId, InviteInfo)> {
    events(out).into_iter().find_map(|e| match e {
        SipEvent::Incoming { call, info, .. } => Some((call, *info)),
        _ => None,
    })
}

/// An in-dialog request from the PBX for a call the agent answered with `ok`.
#[must_use]
pub fn in_dialog(method: &str, ok: &str, cseq: u32, extra: &str, body: &str) -> String {
    format!(
        "{method} sip:agent@192.0.2.10:5070 SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;branch=z9hG4bK-pbx-{method}-{cseq};rport
Max-Forwards: 70
From: {from}
To: {to}
Call-ID: {cid}
CSeq: {cseq} {method}
{extra}Content-Length: *

{body}",
        from = header(ok, "From").unwrap_or_default(),
        to = header(ok, "To").unwrap_or_default(),
        cid = header(ok, "Call-ID").unwrap_or_default(),
    )
}

/// Takes an INVITE from the PBX, answers it and ACKs the 200.
pub fn answered_call(h: &mut Harness, contact_user: &str) -> Option<(CallId, String)> {
    let out = h.recv(&invite_to(contact_user, "", OFFER));
    let (call, _) = incoming(&out)?;
    let out = h
        .cmd(Command::Answer {
            call,
            sdp: ANSWER.replace('\n', "\r\n"),
        })
        .ok()?;
    let ok = responses(&out)
        .into_iter()
        .find(|r| status(r) == Some(200))?;
    h.recv(&in_dialog("ACK", &ok, 101, "", ""));
    Some((call, ok))
}

/// The golden-trace runner. See `tests/FIXTURES.md` for the script format.
pub mod trace {
    use std::collections::BTreeMap;
    use std::fmt::Write;

    use super::{Harness, account, sock, wire};
    use crate::{AccountId, CallId, Command, IpNet, Output, Peer, SipEvent, Transport, Uri};

    /// A played script.
    #[derive(Debug, Clone)]
    pub struct Transcript {
        /// What the stack sent and reported, step by step.
        pub text: String,
        /// Every message fed in, after substitution.
        pub inputs: Vec<Vec<u8>>,
    }

    /// Why a script could not be played.
    #[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
    #[error("step {step}: {why}")]
    pub struct TraceError {
        /// The step's header line.
        pub step: String,
        /// What went wrong.
        pub why: String,
    }

    struct Run {
        h: Harness,
        accounts: Vec<AccountId>,
        calls: Vec<CallId>,
        last_request: BTreeMap<String, String>,
        last_response: BTreeMap<String, String>,
        text: String,
        inputs: Vec<Vec<u8>>,
    }

    fn kv(args: &str) -> BTreeMap<String, String> {
        args.split_whitespace()
            .filter_map(|a| a.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    fn transport(s: &str) -> Option<Transport> {
        match s {
            "udp" => Some(Transport::Udp),
            "tcp" => Some(Transport::Tcp),
            "tls" => Some(Transport::Tls),
            _ => None,
        }
    }

    impl Run {
        fn record(&mut self, out: &[Output]) {
            for o in out {
                match o {
                    Output::Send { to, bytes } | Output::Keepalive { to, bytes } => {
                        let msg = String::from_utf8_lossy(bytes).into_owned();
                        let ms = self.h.now.saturating_duration_since(self.h.t0).as_millis();
                        let _ = writeln!(
                            self.text,
                            "@{ms}ms send {} {}",
                            to.transport.param(),
                            to.addr
                        );
                        for line in msg.replace("\r\n", "\n").lines() {
                            let _ = writeln!(self.text, "| {line}");
                        }
                        let first = msg.split(' ').next().unwrap_or_default().to_owned();
                        if first == "SIP/2.0" {
                            let code = msg.get(8..11).unwrap_or_default().to_owned();
                            self.last_response.insert(code, msg);
                        } else if !first.is_empty() && !first.starts_with('\r') {
                            self.last_request.insert(first, msg);
                        }
                    }
                    Output::Close { conn } => {
                        let _ = writeln!(self.text, "close {conn:?}");
                    }
                    Output::Connect { to } => {
                        let _ = writeln!(self.text, "connect {} {}", to.transport.param(), to.addr);
                    }
                    Output::Event(e) => {
                        match e {
                            SipEvent::Incoming { call, .. } | SipEvent::Dialing { call, .. }
                                if !self.calls.contains(call) =>
                            {
                                self.calls.push(*call);
                            }
                            _ => {}
                        }
                        let _ = writeln!(self.text, "event {}", super::describe(e));
                    }
                }
            }
        }

        fn substitute(&self, msg: &str) -> Result<String, String> {
            let mut out = String::new();
            let mut rest = msg;
            while let Some(start) = rest.find("{{") {
                out.push_str(&rest[..start]);
                let after = &rest[start + 2..];
                let end = after.find("}}").ok_or("unclosed {{")?;
                let token = &after[..end];
                let (key, field) = token.split_once('.').ok_or("placeholder without a dot")?;
                let source = self
                    .last_request
                    .get(key)
                    .or_else(|| self.last_response.get(key))
                    .ok_or_else(|| format!("nothing sent yet for {key}"))?;
                let value = match field {
                    "uri" => source.split(' ').nth(1).map(str::to_owned),
                    "contact-user" => super::contact_user(source),
                    name => super::header(source, name),
                }
                .ok_or_else(|| format!("{key} has no {field}"))?;
                out.push_str(&value);
                rest = &after[end + 2..];
            }
            out.push_str(rest);
            Ok(out)
        }

        fn call(&self, args: &BTreeMap<String, String>) -> Result<CallId, String> {
            let n: usize = args
                .get("call")
                .and_then(|v| v.parse().ok())
                .ok_or("call=N missing")?;
            self.calls
                .get(n.wrapping_sub(1))
                .copied()
                .ok_or_else(|| format!("no call {n}"))
        }

        fn sdp(args: &BTreeMap<String, String>) -> String {
            let sdp = match args.get("sdp").map(String::as_str) {
                Some("HOLD") => super::ANSWER.replace("a=sendrecv", "a=sendonly"),
                _ => super::ANSWER.to_owned(),
            };
            sdp.replace('\n', "\r\n")
        }

        fn command(&mut self, args: &str) -> Result<Vec<Output>, String> {
            let (name, rest) = args.split_once(' ').unwrap_or((args, ""));
            let a = kv(rest);
            let cmd = match name {
                "answer" => Command::Answer {
                    call: self.call(&a)?,
                    sdp: Self::sdp(&a),
                },
                "reject" => Command::Reject {
                    call: self.call(&a)?,
                    code: a.get("code").and_then(|c| c.parse().ok()).ok_or("code=")?,
                },
                "hangup" => Command::Hangup {
                    call: self.call(&a)?,
                    headers: a
                        .get("header")
                        .and_then(|h| h.split_once(':'))
                        .map_or_default(|(n, v)| vec![(n.to_owned(), v.to_owned())]),
                },
                "hold" => Command::Hold {
                    call: self.call(&a)?,
                    sdp: Self::sdp(&a),
                },
                "resume" => Command::Resume {
                    call: self.call(&a)?,
                    sdp: Self::sdp(&a),
                },
                "dtmf" => Command::InfoDtmf {
                    call: self.call(&a)?,
                    digit: a
                        .get("digit")
                        .and_then(|d| d.chars().next())
                        .ok_or("digit=")?,
                },
                "invite" => Command::Invite {
                    account: *self.accounts.first().ok_or("no account")?,
                    target: Uri::parse(a.get("target").ok_or("target=")?)
                        .map_err(|e| e.to_string())?,
                    sdp: Self::sdp(&a),
                    headers: Vec::new(),
                },
                "refer" => Command::Refer {
                    call: self.call(&a)?,
                    target: Uri::parse(a.get("target").ok_or("target=")?)
                        .map_err(|e| e.to_string())?,
                    replaces: match a.get("replaces") {
                        Some(n) => {
                            let n: usize = n.parse().map_err(|_| "replaces=N")?;
                            Some(*self.calls.get(n.wrapping_sub(1)).ok_or("no such call")?)
                        }
                        None => None,
                    },
                },
                other => return Err(format!("unknown command {other}")),
            };
            Ok(match self.h.cmd(cmd) {
                Ok(out) => out,
                Err(e) => {
                    let _ = writeln!(self.text, "error {e}");
                    Vec::new()
                }
            })
        }

        fn step(&mut self, header: &str, body: &str) -> Result<(), String> {
            let (verb, args) = header.split_once(' ').unwrap_or((header, ""));
            let out = match verb {
                "account" => {
                    let a = kv(args);
                    let mut acct = account(a.get("user").map_or("1099", String::as_str));
                    if let Some(r) = a.get("registrar") {
                        acct.registrar = Uri::parse(r).map_err(|e| e.to_string())?;
                    }
                    if let Some(t) = a.get("transport") {
                        acct.transport = transport(t).ok_or("bad transport")?;
                    }
                    if let Some(n) = a.get("next_hop") {
                        acct.next_hop = Some(sock(n));
                    }
                    if let Some(e) = a.get("expires") {
                        acct.expires = e.parse().map_err(|_| "bad expires")?;
                    }
                    if a.get("pbx").map(String::as_str) == Some("aria") {
                        acct.pbx = crate::PbxKind::Aria;
                    }
                    if let Some(t) = a.get("trusted") {
                        acct.trusted_sources = t
                            .split(',')
                            .map(IpNet::parse)
                            .collect::<Result<_, _>>()
                            .map_err(|e| e.to_string())?;
                    }
                    let (id, out) = self.h.add(acct);
                    self.accounts.push(id);
                    out
                }
                "recv" => {
                    let mut parts = args.split_whitespace();
                    let t = parts
                        .next()
                        .and_then(transport)
                        .ok_or("recv <transport> <addr>")?;
                    let addr = sock(parts.next().ok_or("recv <transport> <addr>")?);
                    let msg = self.substitute(&super::strip_comments(body))?;
                    let bytes = wire(&msg);
                    self.inputs.push(bytes.clone());
                    // Over TLS, a message arrives on the agent's own verified
                    // connection (one per script), named for the address's host.
                    let peer = if t == Transport::Tls {
                        Peer {
                            addr,
                            transport: t,
                            conn: Some(crate::ConnId(1)),
                            server_name: Some(addr.ip().to_string()),
                        }
                    } else {
                        Peer::new(addr, t)
                    };
                    self.h.recv_raw(&bytes, peer)
                }
                "advance" => {
                    let ms: u64 = args.trim().parse().map_err(|_| "advance <ms>")?;
                    let target = self.h.now + std::time::Duration::from_millis(ms);
                    // Step deadline by deadline so each output carries its own time.
                    for _ in 0..100_000 {
                        let Some(deadline) = self.h.stack.next_deadline() else {
                            break;
                        };
                        if deadline > target {
                            break;
                        }
                        self.h.now = deadline.max(self.h.now);
                        let out = self.h.stack.on_timer(self.h.now);
                        let stuck =
                            out.is_empty() && self.h.stack.next_deadline() == Some(deadline);
                        self.h.log.extend(out.iter().cloned());
                        self.record(&out);
                        if stuck {
                            break;
                        }
                    }
                    self.h.now = target;
                    let out = self.h.stack.on_timer(self.h.now);
                    self.h.log.extend(out.iter().cloned());
                    out
                }
                "drain" => self.h.drain(),
                "remove" => {
                    let n: usize = kv(args)
                        .get("account")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(1);
                    let id = *self
                        .accounts
                        .get(n.wrapping_sub(1))
                        .ok_or("no such account")?;
                    let out = self.h.stack.remove_account(id, self.h.now);
                    self.h.log.extend(out.iter().cloned());
                    out
                }
                "command" => self.command(args)?,
                other => return Err(format!("unknown step {other}")),
            };
            self.record(&out);
            Ok(())
        }
    }

    /// Plays a script.
    ///
    /// # Errors
    /// A [`TraceError`] naming the step that could not be played.
    pub fn run(script: &str) -> Result<Transcript, TraceError> {
        let mut run = Run {
            h: Harness::new(),
            accounts: Vec::new(),
            calls: Vec::new(),
            last_request: BTreeMap::new(),
            last_response: BTreeMap::new(),
            text: String::new(),
            inputs: Vec::new(),
        };
        let script = script.replace("\r\n", "\n");
        for part in format!("\n{script}").split("\n--- ").skip(1) {
            let (header, body) = part.split_once('\n').unwrap_or((part, ""));
            let header = header.trim();
            let _ = writeln!(run.text, "=== {header}");
            run.step(header, body).map_err(|why| TraceError {
                step: header.to_owned(),
                why,
            })?;
        }
        Ok(Transcript {
            text: run.text,
            inputs: run.inputs,
        })
    }
}

/// Everything in an event, for golden traces (its `Debug` redacts SDP and caller
/// data; a test fixture's are fake and worth seeing).
#[must_use]
pub fn describe(e: &SipEvent) -> String {
    match e {
        SipEvent::Incoming {
            call,
            account,
            info,
        } => format!(
            "Incoming {{ call: {call:?}, account: {account:?}, info: InviteInfo {{ sip_call_id: {:?}, from_uri: {:?}, from_display: {:?}, to_uri: {:?}, request_user: {:?}, diversion: {:?}, history_info: {:?}, flow: FlowHeaders {{ aria_call_id: {:?}, vars: {:?}, caller_lookup: {:?}, truncated: {:?} }}, sdp: {:?} }} }}",
            info.sip_call_id,
            info.from_uri,
            info.from_display,
            info.to_uri,
            info.request_user,
            info.diversion,
            info.history_info,
            info.flow.aria_call_id,
            info.flow.vars,
            info.flow.caller_lookup,
            info.flow.truncated,
            info.sdp
        ),
        SipEvent::Answered { call, sdp } => format!("Answered {{ call: {call:?}, sdp: {sdp:?} }}"),
        SipEvent::ReInvite { call, sdp } => format!("ReInvite {{ call: {call:?}, sdp: {sdp:?} }}"),
        SipEvent::Dtmf { call, digit } => format!("Dtmf {{ call: {call:?}, digit: {digit:?} }}"),
        other => format!("{other:?}"),
    }
}

/// Drops `#` comment lines at the start of a step body and trailing blank lines past
/// the message (a script's spacing between steps).
#[must_use]
pub fn strip_comments(body: &str) -> String {
    let mut lines: Vec<&str> = body.lines().skip_while(|l| l.starts_with('#')).collect();
    // A message with no body ends at its blank line; keep exactly one.
    while lines.len() > 1 && lines.last().is_some_and(|l| l.trim().is_empty()) {
        if lines
            .get(lines.len() - 2)
            .is_some_and(|l| l.trim().is_empty())
        {
            lines.pop();
        } else {
            break;
        }
    }
    let mut s = lines.join("\n");
    s.push('\n');
    s
}
