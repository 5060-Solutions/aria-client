//! Limits and hostile input: sizes, header counts, line lengths, floods, malformed
//! messages (property tests over the fixture corpus), stream framing.

use std::path::Path;

use aria_sip::framing::{Frame, FrameError, StreamFramer};
use aria_sip::testing::{
    Harness, OFFER, account, events, invite_to, registered_user, sent, statuses, udp, wire,
};
use aria_sip::{Limits, Peer, Transport};
use proptest::prelude::*;

fn options_from(i: usize) -> String {
    format!(
        "OPTIONS sip:anyone@192.0.2.10:5070 SIP/2.0
Via: SIP/2.0/UDP 198.51.100.7:5060;branch=z9hG4bK-scan-{i}
Max-Forwards: 70
From: <sip:scanner@198.51.100.7>;tag=s{i}
To: <sip:anyone@192.0.2.10>
Call-ID: scan-{i}
CSeq: 1 OPTIONS
Content-Length: 0

"
    )
}

#[test]
fn oversized_message_rejected_before_parse() {
    let limits = Limits::default();
    assert_eq!(limits.max_datagram, 64 * 1024);
    assert_eq!(limits.max_stream_message, 256 * 1024);
    let mut h = Harness::new();
    registered_user(&mut h, account("1099")).expect("registered");
    // One byte over the datagram limit: dropped, nothing sent, nothing parsed.
    let mut big = vec![b'A'; limits.max_datagram + 1];
    big[..8].copy_from_slice(b"INVITE s");
    let out = h.recv_raw(&big, udp("203.0.113.5:5060"));
    assert_eq!(out, [] as [aria_sip::Output; 0]);
    assert_eq!(h.stack.stats().oversized, 1);
    assert_eq!(h.stack.stats().parse_errors, 0, "rejected before parsing");

    // On a stream, the framer refuses a declared body over the limit at once.
    let mut f = StreamFramer::new(limits.max_stream_message);
    let head = format!(
        "INVITE sip:a@b SIP/2.0\r\nContent-Length: {}\r\n\r\n",
        limits.max_stream_message + 1
    );
    assert_eq!(f.push(head.as_bytes()), Err(FrameError::TooLarge));
    // And a header section that never ends.
    let mut f = StreamFramer::new(limits.max_stream_message);
    let mut res = Ok(Vec::new());
    for _ in 0..300 {
        res = f.push(&[b'x'; 1024]);
        if res.is_err() {
            break;
        }
    }
    assert_eq!(res, Err(FrameError::TooLarge));
}

fn pad_headers(n: usize) -> String {
    use std::fmt::Write;
    (0..n).fold(String::new(), |mut s, i| {
        let _ = writeln!(s, "X-Pad-{i}: x");
        s
    })
}

#[test]
fn header_count_and_line_length_limits() {
    let limits = Limits::default();
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let many = pad_headers(limits.max_headers + 1);
    let out = h.recv(&invite_to(&user, &many, OFFER));
    assert_eq!(
        statuses(&out),
        Vec::<u16>::new(),
        "dropped: {:#?}",
        sent(&out)
    );
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
    let long = format!("X-Long: {}\n", "y".repeat(limits.max_line + 1));
    let out = h.recv(&invite_to(&user, &long, OFFER));
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
    assert!(h.stack.stats().limit_refusals >= 2);
    // Just inside both limits is a call.
    let ok_many = pad_headers(limits.max_headers - 20);
    let out = h.recv(&invite_to(&user, &ok_many, OFFER));
    assert!(aria_sip::testing::incoming(&out).is_some());
}

#[test]
fn per_source_rate_limit_on_unauthenticated_requests() {
    let mut h = Harness::new();
    let mut acct = account("1099");
    acct.trusted_sources = vec![aria_sip::IpNet::parse("198.51.100.0/24").expect("net")];
    registered_user(&mut h, acct).expect("registered");
    let flood = Limits::default().unsolicited_burst as usize * 3;
    let mut answered = 0;
    for i in 0..flood {
        let out = h.recv_on(udp("198.51.100.7:5060"), &options_from(i));
        answered += statuses(&out).len();
    }
    let burst = Limits::default().unsolicited_burst as usize;
    assert_eq!(answered, burst, "the burst is answered, the rest dropped");
    assert!(h.stack.stats().rate_limited >= flood - burst);
    // Another source is not affected.
    let out = h.recv_on(udp("198.51.100.8:5060"), &options_from(10_000));
    assert_eq!(statuses(&out), vec![200]);
    // The bucket refills.
    h.advance(2_000);
    let out = h.recv_on(udp("198.51.100.7:5060"), &options_from(20_000));
    assert_eq!(statuses(&out), vec![200]);
}

#[test]
fn rate_table_is_bounded() {
    let mut h = Harness::with_limits(Limits {
        max_rate_sources: 16,
        ..Limits::default()
    });
    let mut acct = account("1099");
    acct.trusted_sources = vec![aria_sip::IpNet::parse("10.0.0.0/8").expect("net")];
    registered_user(&mut h, acct).expect("registered");
    for i in 0..1_000u32 {
        let ip = format!("10.{}.{}.{}:5060", (i >> 16) & 255, (i >> 8) & 255, i & 255);
        h.recv_on(udp(&ip), &options_from(i as usize));
    }
    assert!(h.stack.stats().rate_sources <= 16);
}

#[test]
fn max_calls_answers_486() {
    let mut h = Harness::with_limits(Limits {
        max_calls: 2,
        ..Limits::default()
    });
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    for i in 0..3 {
        let inv = invite_to(&user, "", OFFER)
            .replace("call-from-pbx-1", &format!("c{i}"))
            .replace("pbx-inv-1", &format!("pbx-inv-{i}"));
        let out = h.recv(&inv);
        if i < 2 {
            assert!(aria_sip::testing::incoming(&out).is_some());
        } else {
            assert_eq!(statuses(&out), vec![486]);
            assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
        }
    }
}

#[test]
fn transaction_table_is_bounded() {
    let mut h = Harness::with_limits(Limits {
        max_transactions: 8,
        unsolicited_burst: 1_000,
        unsolicited_per_sec: 1_000,
        ..Limits::default()
    });
    registered_user(&mut h, account("1099")).expect("registered");
    for i in 0..100 {
        h.recv_on(udp("203.0.113.5:5060"), &options_from(i));
    }
    assert!(h.stack.stats().transactions <= 8);
}

#[test]
fn stream_framer_splits_messages_and_keepalives() {
    let msg = wire(&options_from(1));
    let mut f = StreamFramer::new(Limits::default().max_stream_message);
    let mut input = b"\r\n\r\n".to_vec();
    input.extend_from_slice(&msg);
    input.extend_from_slice(b"\r\n");
    input.extend_from_slice(&msg[..10]);
    let frames = f.push(&input).expect("frames");
    assert_eq!(
        frames,
        vec![Frame::Ping, Frame::Message(msg.clone().into()), Frame::Pong]
    );
    let frames = f.push(&msg[10..]).expect("rest");
    assert_eq!(frames, vec![Frame::Message(msg.into())]);
    // A stream message must say how long it is.
    let mut f = StreamFramer::new(1024);
    assert_eq!(
        f.push(b"OPTIONS sip:a@b SIP/2.0\r\nCSeq: 1 OPTIONS\r\n\r\n"),
        Err(FrameError::NoContentLength)
    );
}

#[test]
fn a_pong_counts_as_alive_on_a_stream() {
    let mut h = Harness::new();
    let mut acct = account("1099");
    acct.transport = Transport::Tcp;
    let (acct, out) = h.add(acct);
    let reg = aria_sip::testing::only_request(&out, "REGISTER");
    let tcp = aria_sip::testing::tcp_peer();
    h.recv_on(
        tcp.clone(),
        &aria_sip::testing::reply(&reg, 200, "OK", &[("Expires", "600")], ""),
    );
    for _ in 0..6 {
        h.advance(31_000);
        h.recv_raw(b"\r\n", tcp.clone());
    }
    assert!(
        !h.log_events()
            .contains(&aria_sip::SipEvent::OptionsFailed { account: acct })
    );
    // Silence after a ping: the flow is dead and the account re-registers.
    let out = h.advance(45_000);
    assert!(events(&out).contains(&aria_sip::SipEvent::OptionsFailed { account: acct }));
}

fn corpus() -> Vec<Vec<u8>> {
    static CORPUS: std::sync::OnceLock<Vec<Vec<u8>>> = std::sync::OnceLock::new();
    CORPUS.get_or_init(load_corpus).clone()
}

fn load_corpus() -> Vec<Vec<u8>> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut out = vec![wire(&options_from(1)), wire(&invite_to("u", "", OFFER))];
    for sub in ["aria", "asterisk", "freeswitch", "aria-flow"] {
        let Ok(rd) = std::fs::read_dir(dir.join(sub)) else {
            continue;
        };
        for e in rd.flatten() {
            if e.path().extension().is_some_and(|x| x == "sip") {
                let script = std::fs::read_to_string(e.path()).unwrap_or_default();
                if let Ok(t) = aria_sip::testing::trace::run(&script) {
                    out.extend(t.inputs);
                }
            }
        }
    }
    out
}

fn feed(bytes: &[u8]) {
    let mut h = Harness::new();
    let _ = registered_user(&mut h, account("1099"));
    h.recv_raw(bytes, udp("203.0.113.5:5060"));
    h.recv_raw(
        bytes,
        Peer::new(aria_sip::testing::sock("203.0.113.5:5060"), Transport::Tcp),
    );
    let mut f = StreamFramer::new(Limits::default().max_stream_message);
    let _ = f.push(bytes);
    let _ = f.push(bytes);
    h.advance(70_000);
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, .. ProptestConfig::default() })]

    #[test]
    fn malformed_corpus_never_panics(
        pick in any::<prop::sample::Index>(),
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>(), 0u8..4), 0..12),
        cut in any::<prop::sample::Index>(),
    ) {
        let corpus = corpus();
        let mut msg = corpus[pick.index(corpus.len())].clone();
        for (at, byte, op) in edits {
            if msg.is_empty() { break; }
            let i = at.index(msg.len());
            match op {
                0 => msg[i] = byte,
                1 => msg.insert(i, byte),
                2 => { msg.remove(i); }
                _ => {
                    let chunk: Vec<u8> = msg[i..].iter().take(16).copied().collect();
                    msg.splice(i..i, chunk);
                }
            }
        }
        if !msg.is_empty() && cut.index(4) == 0 {
            let at = cut.index(msg.len());
            msg.truncate(at);
        }
        feed(&msg);
    }

    #[test]
    fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..2048)) {
        feed(&bytes);
    }

    #[test]
    fn header_soup_never_panics(lines in prop::collection::vec("[ -~]{0,40}", 0..40)) {
        let mut msg = String::from("INVITE sip:x@192.0.2.10 SIP/2.0\r\n");
        for l in lines { msg.push_str(&l); msg.push_str("\r\n"); }
        msg.push_str("\r\n");
        feed(msg.as_bytes());
    }
}

#[test]
fn every_fixture_message_parses() {
    // The corpus itself is well formed: the property tests mutate real messages.
    for m in corpus() {
        assert!(
            aria_sip::message_parses(&m, &Limits::default()),
            "{}",
            String::from_utf8_lossy(&m)
        );
    }
}

// ---- review fixes ----

#[test]
fn byte_at_a_time_header_feed_is_linear() {
    // An unterminated header section dripped one byte per push (slowloris). Before the
    // fix the framer rescanned the whole buffer each time: 64 KiB took ~17 s.
    let mut f = StreamFramer::new(Limits::default().max_stream_message);
    let mut input = b"INVITE sip:a@b SIP/2.0\r\nX-Pad: ".to_vec();
    input.resize(64 * 1024, b'y');
    let t = std::time::Instant::now();
    let mut refused = false;
    for b in &input {
        if f.push(std::slice::from_ref(b)).is_err() {
            refused = true;
            break;
        }
    }
    assert!(
        t.elapsed() < std::time::Duration::from_millis(1500),
        "{:?}",
        t.elapsed()
    );
    // And the header section is capped well below the stream limit.
    assert!(refused, "a 64 KiB header section is refused");
    // A real message fed byte by byte still frames exactly.
    let msg = wire(&options_from(7));
    let mut f = StreamFramer::new(Limits::default().max_stream_message);
    let mut frames = Vec::new();
    for b in &msg {
        frames.extend(f.push(std::slice::from_ref(b)).expect("push"));
    }
    assert_eq!(frames, vec![Frame::Message(msg.into())]);
}

#[test]
fn a_folded_content_length_is_not_the_framing_length() {
    let mut f = StreamFramer::new(1024);
    let msg = b"OPTIONS sip:a@b SIP/2.0\r\nX-Note: hello\r\n Content-Length: 0\r\nContent-Length: 4\r\n\r\nbody";
    let frames = f.push(msg).expect("frames");
    assert_eq!(frames, vec![Frame::Message(msg.to_vec().into())]);
}

#[test]
fn two_content_lengths_are_refused() {
    let mut f = StreamFramer::new(1024);
    assert!(
        f.push(b"OPTIONS sip:a@b SIP/2.0\r\nContent-Length: 0\r\nl: 4\r\n\r\nbody")
            .is_err()
    );
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to(&user, "Content-Length: 3\n", OFFER));
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
}

#[test]
fn control_characters_in_folded_lines_are_refused() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to(
        &user,
        "Diversion: <sip:1555\n \u{0}\u{1b}[31m@evil.example>\n",
        OFFER,
    ));
    assert!(events(&out).is_empty(), "{out:?}");
    assert!(h.stack.stats().parse_errors >= 1);
}

fn dialog_corpus() -> Option<(Harness, Vec<String>)> {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099"))?;
    let (_, ok) = aria_sip::testing::answered_call(&mut h, &user)?;
    let msgs = vec![
        aria_sip::testing::in_dialog(
            "INVITE",
            &ok,
            200,
            "Content-Type: application/sdp\nSession-Expires: 90\n",
            OFFER,
        ),
        aria_sip::testing::in_dialog(
            "UPDATE",
            &ok,
            201,
            "Session-Expires: 120;refresher=uas\n",
            "",
        ),
        aria_sip::testing::in_dialog(
            "INFO",
            &ok,
            202,
            "Content-Type: application/dtmf-relay\n",
            "Signal=5\nDuration=160\n",
        ),
        aria_sip::testing::in_dialog(
            "NOTIFY",
            &ok,
            203,
            "Event: refer\nSubscription-State: active\nContent-Type: message/sipfrag\n",
            "SIP/2.0 180 Ringing\n",
        ),
        aria_sip::testing::in_dialog("OPTIONS", &ok, 204, "", ""),
        aria_sip::testing::in_dialog("BYE", &ok, 205, "", ""),
    ];
    Some((h, msgs))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, .. ProptestConfig::default() })]

    /// The in-dialog handlers (re-INVITE, UPDATE, INFO, NOTIFY, OPTIONS, BYE) on a
    /// live dialog, fed mutated messages.
    #[test]
    fn in_dialog_handlers_never_panic(
        order in prop::collection::vec((any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<u8>()), 1..8),
    ) {
        let (mut h, msgs) = dialog_corpus().expect("a dialog");
        let _ = h.cmd(aria_sip::Command::Refer {
            call: aria_sip::CallId::from_raw(1),
            target: aria_sip::Uri::sip_user("205", "pbx.example.com"),
            replaces: None,
        });
        for (pick, at, byte) in order {
            let mut m = wire(&msgs[pick.index(msgs.len())]);
            let i = at.index(m.len());
            m[i] = byte;
            h.recv_raw(&m, udp("203.0.113.5:5060"));
            let _ = h.cmd(aria_sip::Command::Answer { call: aria_sip::CallId::from_raw(1), sdp: OFFER.to_owned() });
        }
        h.advance(40_000);
    }

    /// Splitting a stream anywhere never changes what it frames into.
    #[test]
    fn chunking_never_changes_the_frames(cuts in prop::collection::vec(any::<prop::sample::Index>(), 0..12)) {
        let mut stream = Vec::new();
        for m in corpus().into_iter().take(12) {
            stream.extend_from_slice(b"\r\n\r\n");
            stream.extend(m);
        }
        let mut whole = StreamFramer::new(Limits::default().max_stream_message);
        let expected = whole.push(&stream);
        let mut points: Vec<usize> = cuts.iter().map(|c| c.index(stream.len())).collect();
        points.sort_unstable();
        let mut chunked = StreamFramer::new(Limits::default().max_stream_message);
        let mut got = Vec::new();
        let mut prev = 0;
        let mut err = None;
        for p in points.into_iter().chain([stream.len()]) {
            match chunked.push(&stream[prev..p]) {
                Ok(f) => got.extend(f),
                Err(e) => { err = Some(e); break; }
            }
            prev = p;
        }
        match expected {
            Ok(frames) => {
                prop_assert_eq!(err, None);
                // A lone "\r\n" at a cut point may read as a pong; messages are what matter.
                let msgs = |v: &[Frame]| v.iter().filter(|f| matches!(f, Frame::Message(_))).cloned().collect::<Vec<_>>();
                prop_assert_eq!(msgs(&got), msgs(&frames));
            }
            Err(e) => prop_assert_eq!(err, Some(e)),
        }
    }
}

#[test]
fn a_dripped_body_is_linear() {
    // Re-review N1: under a ~31 KiB header, 20,000 one-byte body pushes. Before the fix
    // each push re-parsed the header section: about 4 s in a debug build.
    let pad = "y".repeat(31 * 1024);
    let head = format!("OPTIONS sip:a@b SIP/2.0\r\nX-Pad: {pad}\r\nContent-Length: 20000\r\n\r\n");
    let mut f = StreamFramer::new(Limits::default().max_stream_message);
    assert_eq!(f.push(head.as_bytes()), Ok(Vec::new()));
    let t = std::time::Instant::now();
    let mut frames = Vec::new();
    for _ in 0..20_000 {
        frames.extend(f.push(b"z").expect("push"));
    }
    assert!(
        t.elapsed() < std::time::Duration::from_millis(500),
        "{:?}",
        t.elapsed()
    );
    assert_eq!(frames.len(), 1);
}
