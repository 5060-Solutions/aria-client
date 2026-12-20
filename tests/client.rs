//! End-to-end integration tests for [`aria_client::AriaClient`] over real SIP + SRTP.

use std::collections::HashMap;
use std::error::Error;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use aria_client::{
    AccountSpec, Apm, AriaClient, CallAudio, CallState, ClientConfig, ClientEvent, EndReason,
    FRAME_SAMPLES, InboundAudio, MediaSecurity, PbxFlavor, RegistrationState, SipTransport,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, broadcast, mpsc};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

static NEXT_RTP_BASE: AtomicU16 = AtomicU16::new(24_000);

fn free_rtp_range(ip: IpAddr, count: u16) -> (u16, u16) {
    loop {
        let base = NEXT_RTP_BASE.fetch_add(200, Ordering::Relaxed);
        if base >= 60_000 {
            NEXT_RTP_BASE.store(24_000, Ordering::Relaxed);
            continue;
        }
        let end = base + count - 1;
        if let Ok(a) = UdpSocket::bind(SocketAddr::new(ip, base))
            && let Ok(b) = UdpSocket::bind(SocketAddr::new(ip, end))
        {
            drop(a);
            drop(b);
            return (base, end);
        }
    }
}

type SipTx = mpsc::UnboundedSender<Vec<u8>>;

#[derive(Default)]
struct ProxyState {
    users: HashMap<String, SipTx>,
    dialogs: HashMap<String, (SipTx, SipTx)>,
}

struct TestPbx {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl TestPbx {
    async fn start(ip: IpAddr) -> TestResult<Self> {
        let listener = TcpListener::bind(SocketAddr::new(ip, 0)).await?;
        let addr = listener.local_addr()?;
        let state = Arc::new(Mutex::new(ProxyState::default()));
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _peer)) = listener.accept().await else {
                    break;
                };
                let st = Arc::clone(&state);
                tokio::spawn(handle_conn(stream, addr, st));
            }
        });
        Ok(Self { addr, task })
    }

    fn addr(&self) -> SocketAddr {
        self.addr
    }

    fn registrar(&self) -> String {
        format!("sip:{}", self.addr)
    }
}

impl Drop for TestPbx {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle_conn(stream: TcpStream, proxy_addr: SocketAddr, state: Arc<Mutex<ProxyState>>) {
    let (mut reader, mut writer) = stream.into_split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if writer.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });

    let mut buf = Vec::with_capacity(8192);
    let mut tmp = [0_u8; 4096];
    loop {
        while let Some(msg) = take_sip_message(&mut buf) {
            route_sip_message(&msg, proxy_addr, &tx, &state).await;
        }
        match reader.read(&mut tmp).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
        }
    }
}

fn take_sip_message(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    while buf.starts_with(b"\r\n") {
        buf.drain(..2);
    }
    let header_end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let headers = std::str::from_utf8(&buf[..header_end]).ok()?;
    let content_len = headers
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("Content-Length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let total = header_end + 4 + content_len;
    if buf.len() < total {
        return None;
    }
    Some(buf.drain(..total).collect())
}

async fn route_sip_message(
    raw: &[u8],
    proxy_addr: SocketAddr,
    conn_tx: &mpsc::UnboundedSender<Vec<u8>>,
    state: &Arc<Mutex<ProxyState>>,
) {
    let Ok(text) = std::str::from_utf8(raw) else {
        return;
    };
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text, ""));
    let mut lines = head.split("\r\n");
    let Some(start) = lines.next() else {
        return;
    };
    let hdr_lines: Vec<&str> = lines.collect();
    let call_id = header_val(&hdr_lines, "Call-ID").unwrap_or_default();

    if start.starts_with("REGISTER ") {
        let from_hdr = header_val(&hdr_lines, "From").unwrap_or_default();
        if let Some(user) = extract_sip_user(&from_hdr) {
            state.lock().await.users.insert(user, conn_tx.clone());
        }
        let reply = build_register_ok(&hdr_lines);
        let _ = conn_tx.send(reply.into_bytes());
        return;
    }

    if start.starts_with("SIP/2.0 ") {
        let guard = state.lock().await;
        if let Some((caller, callee)) = guard.dialogs.get(&call_id) {
            let peer = if conn_tx.same_channel(caller) {
                callee
            } else {
                caller
            };
            let _ = peer.send(raw.to_vec());
        }
        return;
    }

    if start.starts_with("INVITE ") {
        let Some(target) = start.split_whitespace().nth(1) else {
            return;
        };
        let mut guard = state.lock().await;
        if let Some((caller, callee)) = guard.dialogs.get(&call_id) {
            let peer = if conn_tx.same_channel(caller) {
                callee
            } else {
                caller
            };
            let _ = peer.send(raw.to_vec());
            return;
        }
        if let Some(user) = extract_sip_user(target)
            && let Some(callee) = guard.users.get(&user).cloned()
        {
            guard
                .dialogs
                .insert(call_id, (conn_tx.clone(), callee.clone()));
            drop(guard);
            let forwarded = inject_record_route(start, &hdr_lines, body, proxy_addr);
            let _ = callee.send(forwarded.into_bytes());
        }
        return;
    }

    let guard = state.lock().await;
    if let Some((caller, callee)) = guard.dialogs.get(&call_id) {
        let peer = if conn_tx.same_channel(caller) {
            callee
        } else {
            caller
        };
        let _ = peer.send(raw.to_vec());
    }
}

fn header_val(lines: &[&str], name: &str) -> Option<String> {
    lines.iter().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case(name)
            .then(|| v.trim().to_owned())
    })
}

fn extract_sip_user(value: &str) -> Option<String> {
    let idx = value.find("sip:").or_else(|| value.find("sips:"))?;
    let after_scheme = value[idx..].split_once(':')?.1;
    let user = after_scheme.split('@').next()?;
    let clean = user.trim_start_matches('<').trim();
    (!clean.is_empty()).then(|| clean.to_owned())
}

fn build_register_ok(hdr_lines: &[&str]) -> String {
    let mut out = String::from("SIP/2.0 200 OK\r\n");
    for line in hdr_lines {
        if let Some((k, v)) = line.split_once(':') {
            let name = k.trim();
            if name.eq_ignore_ascii_case("Via")
                || name.eq_ignore_ascii_case("From")
                || name.eq_ignore_ascii_case("Call-ID")
                || name.eq_ignore_ascii_case("CSeq")
                || name.eq_ignore_ascii_case("Contact")
            {
                out.push_str(line);
                out.push_str("\r\n");
            } else if name.eq_ignore_ascii_case("To") {
                if v.contains(";tag=") {
                    out.push_str(line);
                } else {
                    out.push_str("To: ");
                    out.push_str(v.trim());
                    out.push_str(";tag=test-pbx");
                }
                out.push_str("\r\n");
            }
        }
    }
    out.push_str("Expires: 300\r\nContent-Length: 0\r\n\r\n");
    out
}

fn inject_record_route(start: &str, hdr_lines: &[&str], body: &str, proxy: SocketAddr) -> String {
    let mut out = format!("{start}\r\nRecord-Route: <sip:{proxy};lr;transport=tcp>\r\n");
    for line in hdr_lines {
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out.push_str(body);
    out
}

async fn start_client(ip: IpAddr) -> TestResult<AriaClient> {
    let rtp_ports = free_rtp_range(ip, 60);
    Ok(AriaClient::start(ClientConfig {
        user_agent: "aria-client-test/0.1".to_owned(),
        media_ip: Some(ip),
        rtp_ports,
        srtp: MediaSecurity::Required,
        apm: Apm::Off,
        listeners: Vec::new(),
        keepalive_secs: 20,
    })
    .await?)
}

fn spec(user: &str, registrar: String) -> AccountSpec {
    AccountSpec {
        label: format!("test-{user}"),
        registrar,
        outbound_proxy: None,
        user: user.to_owned(),
        password: "secret".to_owned(),
        transport: SipTransport::Tcp,
        pbx: PbxFlavor::Aria,
        expires_secs: 300,
        ca_pem: None,
        trusted_sources: Vec::new(),
    }
}

async fn wait_event<F, T>(
    what: &str,
    rx: &mut broadcast::Receiver<ClientEvent>,
    mut pred: F,
) -> TestResult<T>
where
    F: FnMut(&ClientEvent) -> Option<T>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(ev)) => {
                if let Some(found) = pred(&ev) {
                    return Ok(found);
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(broadcast::error::RecvError::Closed)) => {
                return Err(format!("{what}: client event stream closed unexpectedly").into());
            }
            Err(elapsed) => {
                return Err(format!("timed out waiting for {what}: {elapsed}").into());
            }
        }
    }
}

async fn wait_registered(rx: &mut broadcast::Receiver<ClientEvent>, acct: u64) -> TestResult {
    wait_event("RegistrationChanged", rx, |ev| match ev {
        ClientEvent::RegistrationChanged {
            account_id,
            state: RegistrationState::Registered { .. },
        } if *account_id == acct => Some(()),
        _ => None,
    })
    .await
}

struct Pair {
    pbx: TestPbx,
    alice: AriaClient,
    bob: AriaClient,
    alice_rx: broadcast::Receiver<ClientEvent>,
    bob_rx: broadcast::Receiver<ClientEvent>,
    alice_acct: u64,
}

async fn setup_pair(user_a: &str, user_b: &str) -> TestResult<Pair> {
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let pbx = TestPbx::start(ip).await?;
    let alice = start_client(ip).await?;
    let bob = start_client(ip).await?;
    let mut alice_rx = alice.subscribe();
    let mut bob_rx = bob.subscribe();
    let alice_acct = alice.register(spec(user_a, pbx.registrar())).await?;
    let bob_acct = bob.register(spec(user_b, pbx.registrar())).await?;
    wait_registered(&mut alice_rx, alice_acct).await?;
    wait_registered(&mut bob_rx, bob_acct).await?;
    Ok(Pair {
        pbx,
        alice,
        bob,
        alice_rx,
        bob_rx,
        alice_acct,
    })
}

async fn verify_srtp_audio_and_dtmf(
    pair: &mut Pair,
    call_a: u64,
    call_b: u64,
    audio_a: &CallAudio,
    audio_b: &mut CallAudio,
) -> TestResult {
    let pcm: Vec<i16> = (0..FRAME_SAMPLES * 4)
        .map(|i| {
            if (i / 20).is_multiple_of(2) {
                2_400
            } else {
                -2_400
            }
        })
        .collect();
    audio_a.sink.send_pcm16k(&pcm);

    let mut non_silent = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(InboundAudio::Pcm16k(frame))) =
            tokio::time::timeout(Duration::from_millis(300), audio_b.rx.recv()).await
            && frame.iter().any(|&s| s.unsigned_abs() > 200)
        {
            non_silent = true;
            break;
        }
    }
    assert!(
        non_silent,
        "expected encrypted SRTP PCM audio to reach peer"
    );

    pair.bob.send_dtmf(call_b, '7').await?;
    let digit = wait_event("DtmfReceived", &mut pair.alice_rx, |ev| match ev {
        ClientEvent::DtmfReceived { call_id, digit } if *call_id == call_a => Some(*digit),
        _ => None,
    })
    .await?;
    assert_eq!(digit, '7');
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn full_call_audio_mute_hold_dtmf_and_hangup() -> TestResult {
    let mut pair = setup_pair("1001", "1002").await?;
    let target = format!("sip:1002@{}", pair.pbx.addr());
    let call_a = pair.alice.dial(pair.alice_acct, &target).await?;
    let call_b = wait_event("IncomingCall (1002)", &mut pair.bob_rx, |ev| match ev {
        ClientEvent::IncomingCall { call } => Some(call.call_id),
        _ => None,
    })
    .await?;

    pair.bob.answer(call_b).await?;
    wait_event("CallUpdated Active", &mut pair.alice_rx, |ev| match ev {
        ClientEvent::CallUpdated { call }
            if call.call_id == call_a && call.state == CallState::Active =>
        {
            Some(())
        }
        _ => None,
    })
    .await?;

    let audio_a = pair
        .alice
        .take_audio(call_a)
        .await
        .ok_or("alice audio missing")?;
    let mut audio_b = pair
        .bob
        .take_audio(call_b)
        .await
        .ok_or("bob audio missing")?;

    verify_srtp_audio_and_dtmf(&mut pair, call_a, call_b, &audio_a, &mut audio_b).await?;

    pair.alice.set_mute(call_a, true).await?;
    assert!(audio_a.sink.is_muted());

    pair.alice.set_hold(call_a, true).await?;
    wait_event(
        "CallUpdated local Held",
        &mut pair.alice_rx,
        |ev| match ev {
            ClientEvent::CallUpdated { call }
                if call.call_id == call_a && call.local_hold && call.state == CallState::Held =>
            {
                Some(())
            }
            _ => None,
        },
    )
    .await?;
    wait_event("CallUpdated remote Held", &mut pair.bob_rx, |ev| match ev {
        ClientEvent::CallUpdated { call }
            if call.call_id == call_b && call.remote_hold && call.state == CallState::Held =>
        {
            Some(())
        }
        _ => None,
    })
    .await?;

    pair.alice.set_hold(call_a, false).await?;
    wait_event(
        "CallUpdated resumed Active",
        &mut pair.alice_rx,
        |ev| match ev {
            ClientEvent::CallUpdated { call }
                if call.call_id == call_a
                    && !call.local_hold
                    && call.state == CallState::Active =>
            {
                Some(())
            }
            _ => None,
        },
    )
    .await?;

    pair.alice.hangup(call_a).await?;
    wait_event("CallEnded RemoteHangup", &mut pair.bob_rx, |ev| match ev {
        ClientEvent::CallEnded {
            call_id,
            reason: EndReason::RemoteHangup,
        } if *call_id == call_b => Some(()),
        _ => None,
    })
    .await?;

    pair.alice.shutdown().await?;
    pair.bob.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn decline_incoming_call_notifies_caller() -> TestResult {
    let mut pair = setup_pair("1003", "1004").await?;
    let call_a = pair
        .alice
        .dial(pair.alice_acct, &format!("sip:1004@{}", pair.pbx.addr()))
        .await?;
    let call_b = wait_event("IncomingCall (1004)", &mut pair.bob_rx, |ev| match ev {
        ClientEvent::IncomingCall { call } => Some(call.call_id),
        _ => None,
    })
    .await?;

    pair.bob.decline(call_b, 486).await?;
    let reason = wait_event("CallEnded Rejected", &mut pair.alice_rx, |ev| match ev {
        ClientEvent::CallEnded { call_id, reason } if *call_id == call_a => Some(*reason),
        _ => None,
    })
    .await?;
    assert_eq!(reason, EndReason::Rejected { status: 486 });

    pair.alice.shutdown().await?;
    pair.bob.shutdown().await?;
    Ok(())
}
