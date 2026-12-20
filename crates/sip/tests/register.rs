//! Registration: digest auth, refresh, 423, many accounts, keepalives, drain, and the
//! password staying out of every debug print and log line.

use std::sync::{Arc, Mutex};

use aria_sip::testing::{
    Harness, PASSWORD, account, contact_user, events, header, only_request, pbx, reply, requests,
    sent, tcp_peer,
};
use aria_sip::{RegFailure, SipEvent, Transport, Uri};

const CHALLENGE: &str =
    r#"Digest realm="pbx.example.com", nonce="4b2f1d0c", algorithm=MD5, qop="auth""#;

fn md5_hex(s: &str) -> String {
    use md5::Digest;
    hex::encode(md5::Md5::digest(s.as_bytes()))
}

fn param(header: &str, name: &str) -> Option<String> {
    header.split([',', ' ']).find_map(|p| {
        let (k, v) = p.trim().split_once('=')?;
        (k == name).then(|| v.trim_matches('"').to_owned())
    })
}

#[test]
fn md5_helper_matches_rfc_1321() {
    assert_eq!(md5_hex(""), "d41d8cd98f00b204e9800998ecf8427e");
    assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
}

#[test]
fn register_401_digest_then_200() {
    let mut h = Harness::new();
    let (acct, out) = h.add(account("1099"));
    let first = only_request(&out, "REGISTER");
    assert!(first.starts_with("REGISTER sip:pbx.example.com SIP/2.0\r\n"));
    assert_eq!(header(&first, "Expires").as_deref(), Some("600"));
    assert!(header(&first, "Authorization").is_none());
    assert_eq!(header(&first, "CSeq").as_deref(), Some("1 REGISTER"));
    assert_eq!(sent(&out)[0].0, pbx());

    let out = h.recv(&reply(
        &first,
        401,
        "Unauthorized",
        &[("WWW-Authenticate", CHALLENGE)],
        "",
    ));
    let second = only_request(&out, "REGISTER");
    assert_eq!(header(&second, "CSeq").as_deref(), Some("2 REGISTER"));
    assert_eq!(header(&second, "Call-ID"), header(&first, "Call-ID"));
    assert_ne!(header(&second, "Via"), header(&first, "Via"), "new branch");
    let auth = header(&second, "Authorization").expect("Authorization");
    assert!(auth.starts_with("Digest "));
    assert_eq!(param(&auth, "username").as_deref(), Some("1099"));
    assert_eq!(param(&auth, "realm").as_deref(), Some("pbx.example.com"));
    assert_eq!(param(&auth, "uri").as_deref(), Some("sip:pbx.example.com"));
    assert_eq!(param(&auth, "qop").as_deref(), Some("auth"));
    assert_eq!(param(&auth, "nc").as_deref(), Some("00000001"));
    let cnonce = param(&auth, "cnonce").expect("cnonce");
    let ha1 = md5_hex(&format!("1099:pbx.example.com:{PASSWORD}"));
    let ha2 = md5_hex("REGISTER:sip:pbx.example.com");
    let expected = md5_hex(&format!("{ha1}:4b2f1d0c:00000001:{cnonce}:auth:{ha2}"));
    assert_eq!(param(&auth, "response"), Some(expected));

    let out = h.recv(&reply(&second, 200, "OK", &[("Expires", "300")], ""));
    assert_eq!(
        events(&out),
        vec![SipEvent::Registered {
            account: acct,
            expires: 300
        }]
    );
    assert_eq!(sent(&out), [] as [(aria_sip::Peer, std::string::String); 0]);
}

#[test]
fn register_407_proxy_auth() {
    let mut h = Harness::new();
    let (_, out) = h.add(account("1099"));
    let first = only_request(&out, "REGISTER");
    let out = h.recv(&reply(
        &first,
        407,
        "Proxy Authentication Required",
        &[("Proxy-Authenticate", CHALLENGE)],
        "",
    ));
    let second = only_request(&out, "REGISTER");
    assert!(header(&second, "Proxy-Authorization").is_some());
    assert!(header(&second, "Authorization").is_none());
}

#[test]
fn stale_nonce_retries_once() {
    let mut h = Harness::new();
    let (acct, out) = h.add(account("1099"));
    let first = only_request(&out, "REGISTER");
    let out = h.recv(&reply(
        &first,
        401,
        "Unauthorized",
        &[("WWW-Authenticate", CHALLENGE)],
        "",
    ));
    let second = only_request(&out, "REGISTER");
    let stale = r#"Digest realm="pbx.example.com", nonce="9e9e9e9e", algorithm=MD5, qop="auth", stale=true"#;
    let out = h.recv(&reply(
        &second,
        401,
        "Unauthorized",
        &[("WWW-Authenticate", stale)],
        "",
    ));
    let third = only_request(&out, "REGISTER");
    let auth = header(&third, "Authorization").expect("auth");
    assert_eq!(param(&auth, "nonce").as_deref(), Some("9e9e9e9e"));
    // A second stale challenge in a row is a refusal, not another retry.
    let out = h.recv(&reply(
        &third,
        401,
        "Unauthorized",
        &[("WWW-Authenticate", stale)],
        "",
    ));
    assert_eq!(requests(&out, "REGISTER"), [] as [std::string::String; 0]);
    assert_eq!(
        events(&out),
        vec![SipEvent::RegistrationFailed {
            account: acct,
            reason: RegFailure::AuthRejected
        }]
    );
}

#[test]
fn wrong_password_fails_without_looping() {
    let mut h = Harness::new();
    let (acct, out) = h.add(account("1099"));
    let first = only_request(&out, "REGISTER");
    let out = h.recv(&reply(
        &first,
        401,
        "Unauthorized",
        &[("WWW-Authenticate", CHALLENGE)],
        "",
    ));
    let second = only_request(&out, "REGISTER");
    let out = h.recv(&reply(
        &second,
        401,
        "Unauthorized",
        &[("WWW-Authenticate", CHALLENGE)],
        "",
    ));
    assert_eq!(requests(&out, "REGISTER"), [] as [std::string::String; 0]);
    assert!(events(&out).contains(&SipEvent::RegistrationFailed {
        account: acct,
        reason: RegFailure::AuthRejected
    }));
    // It tries again later, with backoff, not immediately.
    assert_eq!(
        requests(&h.advance(29_000), "REGISTER"),
        [] as [std::string::String; 0]
    );
    assert_eq!(requests(&h.advance(1_200), "REGISTER").len(), 1);
}

#[test]
fn refresh_at_half_expiry() {
    let mut h = Harness::new();
    let (_, out) = h.add(account("1099"));
    let first = only_request(&out, "REGISTER");
    let out = h.recv(&reply(
        &first,
        401,
        "Unauthorized",
        &[("WWW-Authenticate", CHALLENGE)],
        "",
    ));
    let second = only_request(&out, "REGISTER");
    h.recv(&reply(&second, 200, "OK", &[("Expires", "120")], ""));
    assert_eq!(
        requests(&h.advance(59_000), "REGISTER"),
        [] as [std::string::String; 0]
    );
    let out = h.advance(1_200);
    let refresh = only_request(&out, "REGISTER");
    assert_eq!(header(&refresh, "Call-ID"), header(&first, "Call-ID"));
    assert_eq!(header(&refresh, "CSeq").as_deref(), Some("3 REGISTER"));
    // The refresh reuses the nonce, with the next nonce count.
    let auth = header(&refresh, "Authorization").expect("pre-emptive auth");
    assert_eq!(param(&auth, "nc").as_deref(), Some("00000002"));
}

#[test]
fn interval_too_brief_423_uses_min_expires() {
    let mut h = Harness::new();
    let mut acct = account("1099");
    acct.expires = 60;
    let (_, out) = h.add(acct);
    let first = only_request(&out, "REGISTER");
    let out = h.recv(&reply(
        &first,
        423,
        "Interval Too Brief",
        &[("Min-Expires", "180")],
        "",
    ));
    let second = only_request(&out, "REGISTER");
    assert_eq!(header(&second, "Expires").as_deref(), Some("180"));
}

#[test]
fn register_many_accounts_distinct_contact_and_instance() {
    let mut h = Harness::new();
    let (a, out_a) = h.add(account("1099"));
    let mut other = account("1099");
    other.venue = "nord".to_owned();
    other.registrar = Uri::sip("pbx.nord.example");
    let (b, out_b) = h.add(other);
    assert_ne!(a, b);
    let ra = only_request(&out_a, "REGISTER");
    let rb = only_request(&out_b, "REGISTER");
    assert_ne!(contact_user(&ra), contact_user(&rb));
    let instance = |r: &str| {
        header(r, "Contact")
            .and_then(|c| c.split("+sip.instance=").nth(1).map(str::to_owned))
            .expect("+sip.instance")
    };
    assert!(instance(&ra).starts_with("\"<urn:uuid:"));
    assert_ne!(instance(&ra), instance(&rb));
    assert_ne!(header(&ra, "Call-ID"), header(&rb, "Call-ID"));
    // Each 200 lands on its own account.
    let out = h.recv(&reply(&rb, 200, "OK", &[("Expires", "600")], ""));
    assert_eq!(
        events(&out),
        vec![SipEvent::Registered {
            account: b,
            expires: 600
        }]
    );
}

#[test]
fn options_keepalive_three_failures_reregister() {
    let mut h = Harness::new();
    let acct = h.registered(account("1099"));
    let mut options_seen = 0;
    let mut failed = false;
    let mut reregistered = false;
    // Never answer an OPTIONS. Three in a row time out.
    for _ in 0..400 {
        let out = h.advance(1_000);
        options_seen += requests(&out, "OPTIONS")
            .iter()
            .filter(|o| header(o, "CSeq").is_some_and(|c| !c.contains("REGISTER")))
            .count();
        if events(&out).contains(&SipEvent::OptionsFailed { account: acct }) {
            failed = true;
            reregistered = !requests(&out, "REGISTER").is_empty();
            break;
        }
    }
    assert!(failed, "OptionsFailed after three unanswered OPTIONS");
    assert!(reregistered, "a REGISTER goes out at once");
    assert!(options_seen >= 3);
}

#[test]
fn options_answered_with_anything_keeps_the_count_at_zero() {
    let mut h = Harness::new();
    let acct = h.registered(account("1099"));
    for _ in 0..5 {
        let out = h.advance(31_000);
        for o in requests(&out, "OPTIONS") {
            h.recv(&reply(&o, 405, "Method Not Allowed", &[], ""));
        }
        assert!(
            !h.log_events()
                .contains(&SipEvent::OptionsFailed { account: acct })
        );
    }
}

#[test]
fn crlf_keepalive_on_tcp_tls() {
    let mut h = Harness::new();
    let mut acct = account("1099");
    acct.transport = Transport::Tcp;
    let (_, out) = h.add(acct);
    let reg = only_request(&out, "REGISTER");
    assert!(header(&reg, "Via").is_some_and(|v| v.starts_with("SIP/2.0/TCP ")));
    assert!(header(&reg, "Contact").is_some_and(|c| c.contains(";transport=tcp")));
    let (to, _) = sent(&out).remove(0);
    assert_eq!(to.transport, Transport::Tcp);
    h.recv_on(
        tcp_peer(),
        &reply(&reg, 200, "OK", &[("Expires", "600")], ""),
    );
    let out = h.advance(31_000);
    assert!(
        requests(&out, "OPTIONS").is_empty(),
        "no OPTIONS on a stream"
    );
    let pings: Vec<_> = sent(&out)
        .into_iter()
        .filter(|(p, s)| s == "\r\n\r\n" && p.transport == Transport::Tcp)
        .collect();
    assert_eq!(pings.len(), 1, "one double-CRLF ping: {:#?}", sent(&out));
}

#[test]
fn sips_uri_never_downgrades_to_udp() {
    let mut h = Harness::new();
    let mut acct = account("1099");
    acct.registrar = Uri::parse("sips:pbx.example.com").expect("uri");
    acct.transport = Transport::Udp;
    let (_, out) = h.add(acct);
    let (to, reg) = sent(&out).remove(0);
    assert_eq!(to.transport, Transport::Tls);
    assert!(reg.starts_with("REGISTER sips:pbx.example.com SIP/2.0"));
    assert!(header(&reg, "Via").is_some_and(|v| v.starts_with("SIP/2.0/TLS ")));
    assert!(header(&reg, "Contact").is_some_and(|c| c.starts_with("<sips:")));
}

#[test]
fn remove_account_sends_expires_zero() {
    let mut h = Harness::new();
    let acct = h.registered(account("1099"));
    let out = h.stack.remove_account(acct, h.now);
    let reg = only_request(&out, "REGISTER");
    assert_eq!(header(&reg, "Expires").as_deref(), Some("0"));
}

#[test]
fn drain_unregisters_and_503s_new_invites() {
    let mut h = Harness::new();
    let (acct, user) = aria_sip::testing::registered_user(&mut h, account("1099")).expect("reg");
    let out = h.drain();
    let reg = only_request(&out, "REGISTER");
    assert_eq!(header(&reg, "Expires").as_deref(), Some("0"));
    let out = h.recv(&aria_sip::testing::invite_to(
        &user,
        "",
        aria_sip::testing::OFFER,
    ));
    assert_eq!(aria_sip::testing::statuses(&out), vec![503]);
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
    // And no re-registration while draining.
    let out = h.recv(&reply(&reg, 200, "OK", &[("Expires", "0")], ""));
    assert!(events(&out).contains(&SipEvent::Unregistered { account: acct }));
    assert_eq!(
        requests(&h.advance(900_000), "REGISTER"),
        [] as [std::string::String; 0]
    );
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut v) = self.0.lock() {
            v.extend_from_slice(buf);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn digest_password_never_in_debug_or_logs() {
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    // Global, not `with_default`: tracing caches each callsite's interest process-wide,
    // so a thread-local subscriber can miss callsites another test thread hit first.
    // Every test in this binary then logs into the capture, which only strengthens the
    // check below.
    let _ = tracing::subscriber::set_global_default(subscriber);
    {
        let mut h = Harness::new();
        let cfg = account("1099");
        assert!(!format!("{cfg:?}").contains(PASSWORD));
        let (_, out) = h.add(cfg);
        let first = only_request(&out, "REGISTER");
        let out = h.recv(&reply(
            &first,
            401,
            "Unauthorized",
            &[("WWW-Authenticate", CHALLENGE)],
            "",
        ));
        let second = only_request(&out, "REGISTER");
        assert!(!second.contains(PASSWORD));
        h.recv(&reply(&second, 200, "OK", &[], ""));
        assert!(!format!("{:?}", h.log).contains(PASSWORD));
    }
    let logged = capture.0.lock().map_or_default(|v| v.clone());
    let logged = String::from_utf8_lossy(&logged);
    assert!(!logged.is_empty(), "the stack logs at trace");
    assert!(!logged.contains(PASSWORD));
}

// ---- review fixes ----

#[test]
fn a_tiny_grant_is_clamped_to_a_minute() {
    let mut h = Harness::new();
    let (_, out) = h.add(account("1099"));
    let first = only_request(&out, "REGISTER");
    let out = h.recv(&reply(&first, 200, "OK", &[("Expires", "1")], ""));
    assert!(
        events(&out)
            .iter()
            .any(|e| matches!(e, SipEvent::Registered { expires: 60, .. }))
    );
    assert!(
        requests(&h.advance(29_000), "REGISTER").is_empty(),
        "no refresh every 500 ms"
    );
}

#[test]
fn an_account_with_an_unsafe_user_or_venue_is_refused() {
    for (user, venue) in [
        ("1099>", "v"),
        ("10\r\n99", "v"),
        ("", "v"),
        ("1099", "bad\nvenue"),
    ] {
        let mut h = Harness::new();
        let mut acct = account(user);
        acct.venue = venue.to_owned();
        let (id, out) = h.add(acct);
        assert!(requests(&out, "REGISTER").is_empty(), "{user:?} {venue:?}");
        assert_eq!(
            events(&out),
            vec![SipEvent::RegistrationFailed {
                account: id,
                reason: RegFailure::BadConfig
            }]
        );
    }
}

/// The address in a REGISTER's `Via` and `Contact`.
fn advertised(reg: &str) -> Option<(String, String)> {
    Some((header(reg, "Via")?, header(reg, "Contact")?))
}

fn tls_account() -> aria_sip::AccountConfig {
    let mut acct = account("1099");
    acct.transport = Transport::Tls;
    acct
}

#[test]
fn a_tls_only_host_advertises_the_tls_port_on_its_public_ip() {
    // No listener at all (inbound TLS is refused by design): the TLS default port, on
    // the public address, never another transport's port.
    let mut cfg = aria_sip::StackConfig::new("Regular/test", Vec::new());
    cfg.public_addr = Some("203.0.113.5".parse().expect("ip"));
    let mut h = Harness::with_config(cfg);
    let (_, out) = h.add(tls_account());
    let (via, contact) = advertised(&only_request(&out, "REGISTER")).expect("Via and Contact");
    assert!(via.starts_with("SIP/2.0/TLS 203.0.113.5:5061;"), "{via}");
    assert!(contact.contains("@203.0.113.5:5061;"), "{contact}");
}

#[test]
fn a_tls_account_never_advertises_a_udp_listeners_port() {
    let mut cfg = aria_sip::StackConfig::new(
        "Regular/test",
        vec![aria_sip::Listener {
            transport: Transport::Udp,
            addr: "192.0.2.10:5070".parse().expect("addr"),
        }],
    );
    cfg.public_addr = Some("203.0.113.5".parse().expect("ip"));
    let mut h = Harness::with_config(cfg);
    let (_, out) = h.add(tls_account());
    let (via, contact) = advertised(&only_request(&out, "REGISTER")).expect("Via and Contact");
    assert!(via.contains("203.0.113.5:5061"), "{via}");
    assert!(!contact.contains(":5070"), "{contact}");
}

#[test]
fn a_listener_at_port_zero_never_advertises_port_zero() {
    // The runtime reports the bound port (`set_listener`); before that, the
    // transport's default stands in.
    let listener = |port: u16| aria_sip::Listener {
        transport: Transport::Tcp,
        addr: std::net::SocketAddr::from(([192, 0, 2, 10], port)),
    };
    let mut acct = account("1099");
    acct.transport = Transport::Tcp;
    let mut h = Harness::with_config(aria_sip::StackConfig::new(
        "Regular/test",
        vec![listener(0)],
    ));
    let (_, out) = h.add(acct.clone());
    let (via, contact) = advertised(&only_request(&out, "REGISTER")).expect("Via and Contact");
    assert!(via.contains("192.0.2.10:5060;"), "{via}");
    assert!(contact.contains("@192.0.2.10:5060;"), "{contact}");
    let mut h = Harness::with_config(aria_sip::StackConfig::new(
        "Regular/test",
        vec![listener(0)],
    ));
    h.stack
        .set_listener(Transport::Tcp, "192.0.2.10:5072".parse().expect("addr"));
    let (_, out) = h.add(acct);
    let (_, contact) = advertised(&only_request(&out, "REGISTER")).expect("Via and Contact");
    assert!(contact.contains("@192.0.2.10:5072;"), "{contact}");
}

fn connects(out: &[aria_sip::Output]) -> Vec<aria_sip::Peer> {
    out.iter()
        .filter_map(|o| match o {
            aria_sip::Output::Connect { to } => Some(to.clone()),
            _ => None,
        })
        .collect()
}

/// A stack as the runtime runs it: a REGISTER over a stream waits for its flow.
fn connect_first(public: Option<&str>) -> Harness {
    let mut cfg = aria_sip::StackConfig::new("Regular/test", Vec::new());
    cfg.public_addr = public.and_then(|ip| ip.parse().ok());
    let mut h = Harness::with_config(cfg);
    h.stack.set_connect_first(true);
    h
}

/// C9: over TCP or TLS the REGISTER names the flow's own local address (RFC 5626
/// `;ob`), learnt from its connection before the REGISTER is built, not a configured
/// guess.
#[test]
fn a_stream_register_advertises_its_own_flows_local_address() {
    let mut h = connect_first(None);
    let (_, out) = h.add(tls_account());
    assert_eq!(requests(&out, "REGISTER").len(), 0, "waits for the flow");
    let to = connects(&out);
    assert_eq!(to.len(), 1, "{out:?}");
    let mut flow = to[0].clone();
    flow.conn = Some(aria_sip::ConnId(7));
    let local: std::net::SocketAddr = "192.0.2.10:49152".parse().expect("addr");
    let out = h.stack.on_connected(&flow, local, h.now);
    let (via, contact) = advertised(&only_request(&out, "REGISTER")).expect("Via and Contact");
    assert!(via.starts_with("SIP/2.0/TLS 192.0.2.10:49152;"), "{via}");
    assert!(
        contact.contains("@192.0.2.10:49152;transport=tls;ob>"),
        "{contact}"
    );
}

#[test]
fn the_flows_port_goes_with_the_public_ip() {
    let mut h = connect_first(Some("203.0.113.5"));
    let mut acct = account("1099");
    acct.transport = Transport::Tcp;
    let (_, out) = h.add(acct);
    let mut flow = connects(&out)[0].clone();
    flow.conn = Some(aria_sip::ConnId(3));
    let out = h
        .stack
        .on_connected(&flow, "10.0.0.4:40001".parse().expect("addr"), h.now);
    let (via, contact) = advertised(&only_request(&out, "REGISTER")).expect("Via and Contact");
    assert!(via.starts_with("SIP/2.0/TCP 203.0.113.5:40001;"), "{via}");
    assert!(
        contact.contains("@203.0.113.5:40001;transport=tcp;ob>"),
        "{contact}"
    );
}

#[test]
fn a_flow_that_cannot_be_opened_fails_the_registration() {
    let mut h = connect_first(None);
    let (id, out) = h.add(tls_account());
    let to = connects(&out).remove(0);
    let out = h.stack.on_transport_error(&to, h.now);
    assert!(
        events(&out).contains(&SipEvent::RegistrationFailed {
            account: id,
            reason: RegFailure::Transport
        }),
        "{out:?}"
    );
}

#[test]
fn a_new_flow_after_a_lost_one_is_asked_for_and_advertised() {
    let mut h = connect_first(None);
    let mut acct = account("1099");
    acct.transport = Transport::Tcp;
    let (_, out) = h.add(acct);
    let mut flow = connects(&out)[0].clone();
    flow.conn = Some(aria_sip::ConnId(1));
    let out = h
        .stack
        .on_connected(&flow, "192.0.2.10:40001".parse().expect("addr"), h.now);
    let reg = only_request(&out, "REGISTER");
    h.recv_on(
        flow.clone(),
        &reply(&reg, 200, "OK", &[("Expires", "600")], ""),
    );
    // The flow drops: a new one is asked for, and its address advertised.
    let out = h.stack.on_connection_closed(&flow, h.now);
    let again = connects(&out);
    assert_eq!(again.len(), 1, "{out:?}");
    let mut flow2 = again[0].clone();
    flow2.conn = Some(aria_sip::ConnId(2));
    let out = h
        .stack
        .on_connected(&flow2, "192.0.2.10:40002".parse().expect("addr"), h.now);
    let (_, contact) = advertised(&only_request(&out, "REGISTER")).expect("Contact");
    assert!(
        contact.contains("@192.0.2.10:40002;transport=tcp;ob>"),
        "{contact}"
    );
}

/// M2: a connection asked for and never reported (up or failed) can't leave the
/// registration waiting for ever.
#[test]
fn a_flow_never_reported_fails_the_registration() {
    let mut h = connect_first(None);
    let (id, out) = h.add(tls_account());
    assert_eq!(connects(&out).len(), 1);
    let out = h.advance(24_000);
    assert!(
        !events(&out)
            .iter()
            .any(|e| matches!(e, SipEvent::RegistrationFailed { .. }))
    );
    let out = h.advance(1_000);
    assert!(
        events(&out).contains(&SipEvent::RegistrationFailed {
            account: id,
            reason: RegFailure::Transport
        }),
        "{out:?}"
    );
    // The retry asks for a connection again.
    let out = h.advance(30_000);
    assert_eq!(connects(&out).len(), 1, "{out:?}");
}
