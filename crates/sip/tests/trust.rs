//! Who the stack listens to (review I1, I2, I3, I5, I6, M5): trust is (source address,
//! transport, connection); rate budgets are per (transport, source) and per venue;
//! stateless answers store nothing; an INVITE reaches exactly one venue; Aria's flow
//! headers come only from an Aria account's own transport-bound source.

use aria_sip::testing::{
    Harness, OFFER, PBX, account, answered_call, contact_user, events, in_dialog, incoming,
    invite_to, only_request, registered_user, reply, sock, statuses, tcp_peer, tls_peer, udp,
};
use aria_sip::{AccountConfig, ConnId, Limits, PbxKind, Peer, SipEvent, Transport, Uri};
use base64::Engine;

fn b64(s: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s.as_bytes())
}

fn tls_account(user: &str) -> AccountConfig {
    let mut a = account(user);
    a.registrar.scheme = aria_sip::Scheme::Sips;
    a.transport = Transport::Tls;
    a.pbx = PbxKind::Aria;
    a
}

/// Registers `acct`, answering on `peer`; returns (account, contact user).
fn register_on(
    h: &mut Harness,
    acct: AccountConfig,
    peer: Peer,
) -> Option<(aria_sip::AccountId, String)> {
    let (id, out) = h.add(acct);
    let reg = only_request(&out, "REGISTER");
    h.recv_on(peer, &reply(&reg, 200, "OK", &[("Expires", "600")], ""));
    Some((id, contact_user(&reg)?))
}

fn forged_flow() -> String {
    format!(
        "X-Aria-Call-Id: 0b8f3a52-7c1e-4d7a-9a51-3f7f2a6c9e10\nX-Aria-Caller-Lookup: {}\nX-Aria-Flow-Vars: vip=yes\n",
        b64(r#"{"name":"forged"}"#)
    )
}

// ---- I1 ----

#[test]
fn unsolicited_request_on_the_wrong_transport_is_dropped() {
    let mut h = Harness::new();
    let (_, user) = register_on(&mut h, tls_account("1099"), tls_peer()).expect("registered");
    let forged = invite_to(&user, &forged_flow(), OFFER);
    // Spoofed UDP from the PBX's address, to a TLS-only account: nothing at all.
    assert_eq!(h.recv_on(udp(PBX), &forged), [] as [aria_sip::Output; 0]);
    // TCP from the PBX's address: not the account's transport either.
    assert_eq!(
        events(&h.recv_on(tcp_peer(), &forged)),
        [] as [aria_sip::SipEvent; 0]
    );
    // A TLS connection the PBX opened to the agent (not verified by the agent).
    let mut inbound = Peer::new(sock(PBX), Transport::Tls);
    inbound.conn = Some(ConnId(99));
    let out = h.recv_on(inbound, &forged);
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
    assert_eq!(statuses(&out), [] as [u16; 0]);
    assert!(h.stack.stats().untrusted >= 3);
    // Over the agent's own verified TLS connection to the PBX: a call, flow headers and all.
    let out = h.recv_on(tls_peer(), &forged);
    let (_, info) = incoming(&out).expect("a call over the verified flow");
    assert_eq!(
        info.flow.caller_lookup,
        Some(serde_json::json!({"name": "forged"}))
    );
}

#[test]
fn x_aria_headers_are_never_read_from_a_spoofed_source() {
    let mut h = Harness::new();
    let (_, user) = register_on(&mut h, tls_account("1099"), tls_peer()).expect("registered");
    let out = h.recv_on(udp(PBX), &invite_to(&user, &forged_flow(), OFFER));
    assert_eq!(out, [] as [aria_sip::Output; 0]);
    assert!(
        h.log_events()
            .iter()
            .all(|e| !matches!(e, SipEvent::Incoming { .. }))
    );
}

#[test]
fn a_udp_account_does_not_trust_its_registrar_over_tcp() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv_on(tcp_peer(), &invite_to(&user, "", OFFER));
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
    let out = h.recv_on(udp(PBX), &invite_to(&user, "", OFFER));
    assert!(incoming(&out).is_some());
}

// ---- I2 ----

fn options_to(user: &str, i: usize) -> String {
    format!(
        "OPTIONS sip:{user}@192.0.2.10:5070 SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;branch=z9hG4bK-flood-{i}
Max-Forwards: 70
From: <sip:flood@203.0.113.5>;tag=f{i}
To: <sip:{user}@192.0.2.10>
Call-ID: flood-{i}
CSeq: 1 OPTIONS
Content-Length: 0

"
    )
}

#[test]
fn a_udp_flood_from_the_pbx_ip_does_not_drop_its_tls_invites() {
    let mut h = Harness::new();
    // Venue A is on UDP (so UDP from the PBX is trusted and budgeted); venue B on TLS.
    let (_, user_a) = register_on(&mut h, account("2001"), udp(PBX)).expect("registered");
    let (b, user_b) = register_on(&mut h, tls_account("1099"), tls_peer()).expect("registered");
    for i in 0..500 {
        h.recv_on(udp(PBX), &options_to(&user_a, i));
    }
    assert!(h.stack.stats().rate_limited > 0, "the flood was limited");
    let out = h.recv_on(tls_peer(), &invite_to(&user_b, "", OFFER));
    assert!(
        events(&out)
            .iter()
            .any(|e| matches!(e, SipEvent::Incoming { account, .. } if *account == b)),
        "the TLS INVITE still arrives"
    );
}

#[test]
fn one_venue_flood_does_not_starve_another_venue_on_the_same_pbx() {
    let mut h = Harness::new();
    let (_, user_a) = registered_user(&mut h, account("2001")).expect("a");
    let mut other = account("2002");
    other.registrar = Uri::sip("pbx.example.com");
    let (b, user_b) = registered_user(&mut h, other).expect("b");
    let mut answered_a = 0;
    for i in 0..200 {
        answered_a += statuses(&h.recv(&options_to(&user_a, i))).len();
    }
    assert!(answered_a <= Limits::default().unsolicited_burst as usize);
    let out = h.recv(&invite_to(&user_b, "", OFFER));
    assert!(
        events(&out)
            .iter()
            .any(|e| matches!(e, SipEvent::Incoming { account, .. } if *account == b))
    );
}

// ---- I3 ----

#[test]
fn stateless_481_and_orphan_cancel_floods_keep_the_table_bounded() {
    let mut h = Harness::with_limits(Limits {
        max_transactions: 8,
        ..Limits::default()
    });
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let mut first_481 = None;
    for i in 0..5001 {
        let tagged = options_to(&user, i).replace(
            &format!("To: <sip:{user}@192.0.2.10>"),
            &format!("To: <sip:{user}@192.0.2.10>;tag=nodialog{i}"),
        );
        let out = h.recv(&tagged);
        if first_481.is_none() {
            first_481 = statuses(&out).first().copied();
        }
        let cancel = options_to(&user, 100_000 + i)
            .replace("OPTIONS sip:", "CANCEL sip:")
            .replace("CSeq: 1 OPTIONS", "CSeq: 1 CANCEL");
        h.recv(&cancel);
    }
    assert_eq!(first_481, Some(481), "answered, statelessly");
    assert!(h.stack.stats().transactions <= 8, "{:?}", h.stack.stats());
}

// ---- I5 ----

#[test]
fn a_venue_b_call_never_reaches_venue_a() {
    let mut h = Harness::new();
    let mut a = account("1099");
    a.venue = "a".to_owned();
    a.registrar = Uri::sip("a.example.com");
    let (id_a, _) = registered_user(&mut h, a).expect("a");
    let mut b = account("1099");
    b.venue = "b".to_owned();
    b.registrar = Uri::sip("b.example.com");
    let (id_b, _) = registered_user(&mut h, b).expect("b");
    let to_aor = |host: &str, n: u32| {
        invite_to("X", "", OFFER)
            .replace(
                "INVITE sip:X@192.0.2.10:5070;transport=udp",
                &format!("INVITE sip:1099@{host}"),
            )
            .replace("call-from-pbx-1", &format!("aor-{n}"))
            .replace("pbx-inv-1", &format!("aor-{n}"))
    };
    let out = h.recv(&to_aor("b.example.com", 1));
    assert!(
        events(&out)
            .iter()
            .any(|e| matches!(e, SipEvent::Incoming { account, .. } if *account == id_b))
    );
    let out = h.recv(&to_aor("a.example.com", 2));
    assert!(
        events(&out)
            .iter()
            .any(|e| matches!(e, SipEvent::Incoming { account, .. } if *account == id_a))
    );
    // The bare extension at the agent's own address could be either venue: refused.
    let out = h.recv(&to_aor("192.0.2.10:5070", 3));
    assert_eq!(statuses(&out), vec![404]);
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
}

#[test]
fn contact_users_are_unique_across_many_accounts() {
    let mut h = Harness::new();
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..300 {
        let mut a = account("1099");
        a.registrar = Uri::sip(&format!("v{i}.example.com"));
        let (_, out) = h.add(a);
        let user = contact_user(&only_request(&out, "REGISTER")).expect("user");
        assert!(
            user.len() >= "1099-".len() + 12,
            "at least 48 random bits: {user}"
        );
        assert!(seen.insert(user));
    }
}

// ---- I6 ----

#[test]
fn x_aria_headers_are_read_only_for_aria_accounts() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to(&user, &forged_flow(), OFFER));
    let (_, info) = incoming(&out).expect("call");
    assert_eq!(
        info.flow,
        aria_sip::FlowHeaders::default(),
        "an Asterisk-style account ignores X-Aria-*"
    );
}

#[test]
fn a_duplicated_x_aria_header_voids_the_flow_headers() {
    let mut h = Harness::new();
    let mut acct = account("1099");
    acct.pbx = PbxKind::Aria;
    acct.transport = Transport::Tcp;
    let (_, user) = register_on(&mut h, acct, tcp_peer()).expect("registered");
    let extra = format!(
        "{}X-Aria-Caller-Lookup: {}\n",
        forged_flow(),
        b64(r#"{"name":"second"}"#)
    );
    let out = h.recv_on(tcp_peer(), &invite_to(&user, &extra, OFFER));
    let (_, info) = incoming(&out).expect("call");
    assert_eq!(info.flow, aria_sip::FlowHeaders::default());
    // One copy of each: read.
    let mut h = Harness::new();
    let mut acct = account("1099");
    acct.pbx = PbxKind::Aria;
    acct.transport = Transport::Tcp;
    let (_, user) = register_on(&mut h, acct, tcp_peer()).expect("registered");
    let out = h.recv_on(tcp_peer(), &invite_to(&user, &forged_flow(), OFFER));
    let (_, info) = incoming(&out).expect("call");
    assert!(info.flow.caller_lookup.is_some());
}

// ---- M5 ----

#[test]
fn in_dialog_request_from_another_source_is_dropped() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (_, ok) = answered_call(&mut h, &user).expect("call");
    let out = h.recv_on(
        udp("198.51.100.66:5060"),
        &in_dialog("BYE", &ok, 102, "", ""),
    );
    assert!(out.is_empty(), "{out:?}");
    // The same BYE from the PBX ends the call.
    let out = h.recv(&in_dialog("BYE", &ok, 102, "", ""));
    assert_eq!(statuses(&out), vec![200]);
}

// ---- re-review N3, N4, N5 ----

#[test]
fn an_aria_account_over_udp_reads_no_x_aria_headers() {
    let mut h = Harness::new();
    let mut acct = account("1099");
    acct.pbx = PbxKind::Aria;
    let (_, user) = registered_user(&mut h, acct).expect("registered");
    let out = h.recv(&invite_to(&user, &forged_flow(), OFFER));
    let (_, info) = incoming(&out).expect("the call still arrives");
    assert_eq!(
        info.flow,
        aria_sip::FlowHeaders::default(),
        "UDP sources are spoofable"
    );
    // Over TCP the same Aria account would read them.
    let mut h = Harness::new();
    let mut acct = account("1099");
    acct.pbx = PbxKind::Aria;
    acct.transport = Transport::Tcp;
    let (_, out) = h.add(acct);
    let reg = only_request(&out, "REGISTER");
    h.recv_on(
        tcp_peer(),
        &reply(&reg, 200, "OK", &[("Expires", "600")], ""),
    );
    let user = contact_user(&reg).expect("user");
    let out = h.recv_on(tcp_peer(), &invite_to(&user, &forged_flow(), OFFER));
    let (_, info) = incoming(&out).expect("call");
    assert!(info.flow.caller_lookup.is_some());
}

#[test]
fn a_response_from_another_flow_is_ignored() {
    let mut h = Harness::new();
    let (_, out) = h.add(tls_account("1099"));
    let reg = only_request(&out, "REGISTER");
    let ok = reply(&reg, 200, "OK", &[("Expires", "600")], "");
    // The right branch, from a UDP stranger and from the PBX's address over UDP.
    for peer in [udp("198.51.100.66:5060"), udp(PBX)] {
        let out = h.recv_on(peer, &ok);
        assert!(events(&out).is_empty(), "{out:?}");
    }
    // On the agent's own TLS flow: registered.
    let out = h.recv_on(tls_peer(), &ok);
    assert!(
        events(&out)
            .iter()
            .any(|e| matches!(e, SipEvent::Registered { .. }))
    );
}

#[test]
fn an_ipv6_registrar_matches_the_bare_extension() {
    let mut h = Harness::new();
    let mut acct = account("1099");
    acct.registrar = Uri::parse("sip:[2001:db8::5]").expect("uri");
    let (id, _) = registered_user(&mut h, acct).expect("registered");
    let inv = invite_to("X", "", OFFER).replace(
        "INVITE sip:X@192.0.2.10:5070;transport=udp",
        "INVITE sip:1099@[2001:db8::5]",
    );
    let out = h.recv(&inv);
    assert!(
        events(&out)
            .iter()
            .any(|e| matches!(e, SipEvent::Incoming { account, .. } if *account == id)),
        "{out:?}"
    );
}
