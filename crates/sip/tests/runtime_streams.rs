//! Review I4 on real sockets: connections from sources no account trusts are closed at
//! once, connection caps per source and per runtime, the idle timeout and the
//! header-arrival (slowloris) timeout.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use aria_sip::runtime::{SipHandle, SipRuntime, TlsConfig};
use aria_sip::testing::{account, sock};
use aria_sip::{IpNet, Limits, Listener, SipEvent, SipStack, StackConfig, Transport, Uri};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

type Started = (SocketAddr, mpsc::Receiver<SipEvent>, SipHandle, TcpListener);

async fn start(limits: Limits, trusted: &str) -> Result<Started, Box<dyn std::error::Error>> {
    let local = vec![
        Listener {
            transport: Transport::Udp,
            addr: sock("127.0.0.1:0"),
        },
        Listener {
            transport: Transport::Tcp,
            addr: sock("127.0.0.1:0"),
        },
    ];
    let mut cfg = StackConfig::new("Regular/test", local);
    cfg.limits = limits;
    let (runtime, events, handle) =
        SipRuntime::bind(SipStack::new(cfg, [3; 32]), TlsConfig::webpki()).await?;
    let agent = runtime
        .local_addr(Transport::Tcp)
        .ok_or("no tcp listener")?;
    tokio::spawn(runtime.run());
    // A TCP account that trusts `trusted`; its registrar is a listener nobody answers.
    let pbx = TcpListener::bind("127.0.0.1:0").await?;
    let pbx_addr = pbx.local_addr()?;
    let mut acct = account("1099");
    acct.registrar = Uri::parse(&format!("sip:127.0.0.1:{};transport=tcp", pbx_addr.port()))?;
    acct.transport = Transport::Tcp;
    acct.next_hop = Some(pbx_addr);
    acct.trusted_sources = vec![IpNet::parse(trusted)?];
    handle.add_account(acct).await?;
    Ok((agent, events, handle, pbx))
}

/// Whether the agent closes `s` within `within` (read returns 0 or an error).
async fn closed_within(s: &mut TcpStream, within: Duration) -> bool {
    let mut buf = [0u8; 64];
    match tokio::time::timeout(within, s.read(&mut buf)).await {
        Ok(Ok(0) | Err(_)) => true,
        Ok(Ok(_)) | Err(_) => false,
    }
}

fn quick() -> Limits {
    Limits {
        stream_idle: Duration::from_millis(400),
        header_timeout: Duration::from_millis(400),
        ..Limits::default()
    }
}

#[tokio::test]
async fn a_connection_from_an_untrusted_source_is_closed_at_once() {
    let (agent, _ev, _h, _pbx) = start(Limits::default(), "10.0.0.0/8").await.expect("start");
    let mut s = TcpStream::connect(agent).await.expect("connect");
    assert!(closed_within(&mut s, Duration::from_secs(2)).await);
}

#[tokio::test]
async fn connections_per_source_are_capped() {
    let limits = Limits {
        max_connections_per_source: 2,
        ..Limits::default()
    };
    let (agent, _ev, _h, _pbx) = start(limits, "127.0.0.0/8").await.expect("start");
    let mut a = TcpStream::connect(agent).await.expect("a");
    let mut b = TcpStream::connect(agent).await.expect("b");
    let mut c = TcpStream::connect(agent).await.expect("c");
    assert!(
        closed_within(&mut c, Duration::from_secs(2)).await,
        "the third is refused"
    );
    assert!(!closed_within(&mut a, Duration::from_millis(300)).await);
    assert!(!closed_within(&mut b, Duration::from_millis(300)).await);
}

#[tokio::test]
async fn connections_per_runtime_are_capped() {
    let limits = Limits {
        max_connections: 1,
        ..Limits::default()
    };
    let (agent, _ev, _h, _pbx) = start(limits, "127.0.0.0/8").await.expect("start");
    // The account's own outgoing connection to its registrar counts too, so the first
    // inbound connection is already over.
    let mut a = TcpStream::connect(agent).await.expect("a");
    assert!(closed_within(&mut a, Duration::from_secs(2)).await);
}

#[tokio::test]
async fn an_idle_inbound_connection_is_closed() {
    let (agent, _ev, _h, _pbx) = start(quick(), "127.0.0.0/8").await.expect("start");
    let mut s = TcpStream::connect(agent).await.expect("connect");
    let t = Instant::now();
    assert!(closed_within(&mut s, Duration::from_secs(3)).await);
    assert!(t.elapsed() >= Duration::from_millis(300));
}

#[tokio::test]
async fn a_slow_header_is_closed_even_while_bytes_trickle() {
    let limits = Limits {
        stream_idle: Duration::from_secs(30),
        header_timeout: Duration::from_millis(500),
        ..Limits::default()
    };
    let (agent, _ev, _h, _pbx) = start(limits, "127.0.0.0/8").await.expect("start");
    let mut s = TcpStream::connect(agent).await.expect("connect");
    let t = Instant::now();
    let mut closed = false;
    for b in b"OPTIONS sip:x@y SIP/2.0\r\nVia: SIP/2.0/TCP 127.0.0.1;branch=z9hG4bKslow\r\nX-Pad: "
        .iter()
        .cycle()
        .take(400)
    {
        if s.write_all(&[*b]).await.is_err() {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        if t.elapsed() > Duration::from_secs(3) {
            break;
        }
    }
    if !closed {
        closed = closed_within(&mut s, Duration::from_secs(2)).await;
    }
    assert!(closed, "slowloris kept its connection");
    assert!(t.elapsed() < Duration::from_secs(4));
}

/// Re-review N2 on real sockets: the registrar drops the registration's TCP
/// connection; the agent connects again and registers within seconds, and the next
/// INVITE, sent over the new connection, is a call.
#[tokio::test]
async fn a_dropped_registration_flow_is_registered_again_and_carries_the_next_call() {
    use aria_sip::framing::{Frame, StreamFramer};
    use aria_sip::testing::{OFFER, contact_user, invite_to, reply, wire};

    async fn next_message(sock: &mut TcpStream, framer: &mut StreamFramer) -> Option<String> {
        let mut buf = vec![0u8; 8192];
        loop {
            let n = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf))
                .await
                .ok()?
                .ok()?;
            if n == 0 {
                return None;
            }
            for f in framer.push(buf.get(..n)?).ok()? {
                if let Frame::Message(m) = f {
                    return Some(String::from_utf8_lossy(&m).into_owned());
                }
            }
        }
    }

    let (_agent, mut events, _h, pbx) = start(Limits::default(), "127.0.0.0/8")
        .await
        .expect("start");
    let (mut first, _) = tokio::time::timeout(Duration::from_secs(5), pbx.accept())
        .await
        .expect("connects")
        .expect("accept");
    let mut framer = StreamFramer::new(Limits::default().max_stream_message);
    let reg = next_message(&mut first, &mut framer)
        .await
        .expect("REGISTER");
    first
        .write_all(&wire(&reply(&reg, 200, "OK", &[("Expires", "600")], "")))
        .await
        .expect("200");
    let registered = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("event");
    assert!(matches!(registered, Some(SipEvent::Registered { .. })));
    // The PBX restarts: the flow is gone.
    drop(first);
    let t = Instant::now();
    let (mut second, _) = tokio::time::timeout(Duration::from_secs(5), pbx.accept())
        .await
        .expect("the agent connects again")
        .expect("accept");
    let mut framer = StreamFramer::new(Limits::default().max_stream_message);
    let again = next_message(&mut second, &mut framer)
        .await
        .expect("REGISTER again");
    assert!(again.starts_with("REGISTER "));
    assert!(t.elapsed() < Duration::from_secs(5));
    second
        .write_all(&wire(&reply(&again, 200, "OK", &[("Expires", "600")], "")))
        .await
        .expect("200");
    let user = contact_user(&again).expect("user");
    let inv = invite_to(&user, "", OFFER).replace("203.0.113.5", "127.0.0.1");
    second.write_all(&wire(&inv)).await.expect("INVITE");
    let mut got_call = false;
    for _ in 0..6 {
        match tokio::time::timeout(Duration::from_secs(5), events.recv()).await {
            Ok(Some(SipEvent::Incoming { .. })) => {
                got_call = true;
                break;
            }
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    assert!(got_call, "the INVITE on the new flow is a call");
}

/// Re-review N7 on real sockets: a TCP call delivered on the PBX's own connection stays
/// up through silence longer than the idle timeout, and either side can hang up.
#[tokio::test]
async fn a_silent_tcp_call_can_still_be_hung_up_by_either_side() {
    use aria_sip::Command;
    use aria_sip::framing::{Frame, StreamFramer};
    use aria_sip::testing::{
        ANSWER, OFFER, contact_user, header, in_dialog, invite_to, reply, wire,
    };

    /// Reads the next message, keeping any others that arrived in the same read.
    async fn next_message(
        sock: &mut TcpStream,
        framer: &mut StreamFramer,
        queue: &mut std::collections::VecDeque<String>,
    ) -> Option<String> {
        let mut buf = vec![0u8; 8192];
        while queue.is_empty() {
            let n = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf))
                .await
                .ok()?
                .ok()?;
            if n == 0 {
                return None;
            }
            for f in framer.push(buf.get(..n)?).ok()? {
                if let Frame::Message(m) = f {
                    queue.push_back(String::from_utf8_lossy(&m).into_owned());
                }
            }
        }
        queue.pop_front()
    }

    for agent_hangs_up in [true, false] {
        let limits = Limits {
            stream_idle: Duration::from_millis(300),
            ..Limits::default()
        };
        let (agent, mut events, handle, pbx) = start(limits, "127.0.0.0/8").await.expect("start");
        // The registration flow (agent -> PBX).
        let (mut flow, _) = pbx.accept().await.expect("accept");
        let mut flow_framer = StreamFramer::new(Limits::default().max_stream_message);
        let mut flow_queue = std::collections::VecDeque::new();
        let reg = next_message(&mut flow, &mut flow_framer, &mut flow_queue)
            .await
            .expect("REGISTER");
        flow.write_all(&wire(&reply(&reg, 200, "OK", &[("Expires", "600")], "")))
            .await
            .expect("200");
        let _ = tokio::time::timeout(Duration::from_secs(5), events.recv()).await;
        // The PBX calls on a connection of its own.
        let mut leg = TcpStream::connect(agent).await.expect("connect");
        let mut leg_framer = StreamFramer::new(Limits::default().max_stream_message);
        let mut leg_queue = std::collections::VecDeque::new();
        let user = contact_user(&reg).expect("user");
        let inv = invite_to(&user, "", OFFER)
            .replace("203.0.113.5", "127.0.0.1")
            .replace("SIP/2.0/UDP", "SIP/2.0/TCP");
        leg.write_all(&wire(&inv)).await.expect("INVITE");
        let call = loop {
            match tokio::time::timeout(Duration::from_secs(5), events.recv()).await {
                Ok(Some(SipEvent::Incoming { call, .. })) => break call,
                Ok(Some(_)) => {}
                other => panic!("no call: {other:?}"),
            }
        };
        handle
            .command(Command::Answer {
                call,
                sdp: ANSWER.to_owned(),
            })
            .await
            .expect("answer");
        let mut ok = String::new();
        while !ok.starts_with("SIP/2.0 200") {
            ok = next_message(&mut leg, &mut leg_framer, &mut leg_queue)
                .await
                .expect("a response");
        }
        leg.write_all(&wire(&in_dialog("ACK", &ok, 101, "", "")))
            .await
            .expect("ACK");
        // Silence well past the idle timeout.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        if agent_hangs_up {
            handle
                .command(Command::Hangup {
                    call,
                    headers: vec![],
                })
                .await
                .expect("hangup");
            // The BYE reaches the PBX, over the registration flow.
            let bye = next_message(&mut flow, &mut flow_framer, &mut flow_queue)
                .await
                .expect("a BYE reaches the PBX");
            assert!(bye.starts_with("BYE "), "{bye}");
            assert_eq!(header(&bye, "Call-ID"), header(&ok, "Call-ID"));
        } else {
            // The PBX's own connection is still there: its BYE gets a 200.
            leg.write_all(&wire(&in_dialog("BYE", &ok, 102, "", "")))
                .await
                .expect("BYE");
            let resp = next_message(&mut leg, &mut leg_framer, &mut leg_queue)
                .await
                .expect("the call's connection was kept");
            assert!(resp.starts_with("SIP/2.0 200"), "{resp}");
        }
    }
}

/// C9 on real sockets: the REGISTER's `Via` and `Contact` name the port the agent's
/// own connection comes from (the flow, RFC 5626 `;ob`), not its TCP listener's.
#[tokio::test]
async fn a_register_over_tcp_advertises_the_flows_own_port() {
    let (agent, _ev, _h, pbx) = start(Limits::default(), "127.0.0.0/8")
        .await
        .expect("start");
    let (mut s, from) = tokio::time::timeout(Duration::from_secs(5), pbx.accept())
        .await
        .expect("the agent connects")
        .expect("accept");
    let mut buf = vec![0u8; 8192];
    let mut text = String::new();
    while !text.contains("\r\n\r\n") {
        let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf))
            .await
            .expect("a REGISTER")
            .expect("read");
        assert!(n > 0, "closed");
        text.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    assert!(text.starts_with("REGISTER "), "{text}");
    assert_ne!(from.port(), agent.port());
    let port = format!("127.0.0.1:{}", from.port());
    let via = aria_sip::testing::header(&text, "Via").expect("Via");
    let contact = aria_sip::testing::header(&text, "Contact").expect("Contact");
    assert!(via.starts_with(&format!("SIP/2.0/TCP {port};")), "{via}");
    assert!(
        contact.contains(&format!("@{port};transport=tcp;ob>")),
        "{contact}"
    );
}
