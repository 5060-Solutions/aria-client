//! Re-review N2: registrations are bound to the connection (flow) that carried them,
//! RFC 5626 style. When that connection closes the account registers again at once,
//! keepalive liveness is the flow's own, and the Contact says `;ob` with a `reg-id`.

use aria_sip::testing::{
    Harness, OFFER, account, contact_user, events, header, incoming, invite_to, only_request,
    reply, requests, sent, tcp_peer, tls_peer,
};
use aria_sip::{AccountConfig, ConnId, PbxKind, Peer, Scheme, SipEvent, Transport};

fn tcp_on(conn: u64) -> Peer {
    let mut p = tcp_peer();
    p.conn = Some(ConnId(conn));
    p
}

fn tls_on(conn: u64) -> Peer {
    let mut p = tls_peer();
    p.conn = Some(ConnId(conn));
    p
}

fn tcp_account() -> AccountConfig {
    let mut a = account("1099");
    a.transport = Transport::Tcp;
    a
}

fn tls_account() -> AccountConfig {
    let mut a = account("1099");
    a.registrar.scheme = Scheme::Sips;
    a.transport = Transport::Tls;
    a.pbx = PbxKind::Aria;
    a
}

/// Adds `acct` and answers its REGISTER with 200 on `flow`; returns the REGISTER.
fn register_over(h: &mut Harness, acct: AccountConfig, flow: Peer) -> String {
    let (_, out) = h.add(acct);
    let reg = only_request(&out, "REGISTER");
    h.recv_on(flow, &reply(&reg, 200, "OK", &[("Expires", "600")], ""));
    reg
}

#[test]
fn the_contact_asks_for_outbound_flows() {
    let mut h = Harness::new();
    let reg = register_over(&mut h, tcp_account(), tcp_on(5));
    let contact = header(&reg, "Contact").unwrap_or_default();
    assert!(contact.contains(";ob>"), "{contact}");
    assert!(contact.contains(";reg-id=1"), "{contact}");
    assert!(contact.contains("+sip.instance="), "{contact}");
    assert!(header(&reg, "Supported").is_some_and(|s| s.contains("outbound")));
}

#[test]
fn closing_the_registration_flow_reregisters_at_once_and_calls_use_the_new_flow() {
    let mut h = Harness::new();
    let first = register_over(&mut h, tls_account(), tls_on(5));
    let user = contact_user(&first).unwrap_or_default();
    let out = h.stack.on_connection_closed(&tls_on(5), h.now);
    let again = only_request(&out, "REGISTER");
    assert!(
        again.starts_with("REGISTER "),
        "re-registered at once: {out:?}"
    );
    // The new REGISTER goes out without a connection: the runtime opens a new flow.
    assert!(sent(&out).iter().all(|(p, _)| p.conn.is_none()));
    h.recv_on(
        tls_on(6),
        &reply(&again, 200, "OK", &[("Expires", "600")], ""),
    );
    // The PBX calls over the new flow: a call.
    let out = h.recv_on(tls_on(6), &invite_to(&user, "", OFFER));
    assert!(incoming(&out).is_some());
    // Anything still claiming to be the old flow is not trusted.
    let stale = invite_to(&user, "", OFFER)
        .replace("call-from-pbx-1", "stale-1")
        .replace("pbx-inv-1", "stale-1");
    let out = h.recv_on(tls_on(5), &stale);
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
}

#[test]
fn closing_another_connection_changes_nothing() {
    let mut h = Harness::new();
    register_over(&mut h, tcp_account(), tcp_on(5));
    let out = h.stack.on_connection_closed(&tcp_on(99), h.now);
    assert_eq!(requests(&out, "REGISTER"), [] as [std::string::String; 0]);
}

#[test]
fn a_flow_lost_again_at_once_backs_off() {
    let mut h = Harness::new();
    register_over(&mut h, tcp_account(), tcp_on(5));
    let out = h.stack.on_connection_closed(&tcp_on(5), h.now);
    let again = only_request(&out, "REGISTER");
    h.recv_on(
        tcp_on(6),
        &reply(&again, 200, "OK", &[("Expires", "600")], ""),
    );
    h.advance(1_000);
    let out = h.stack.on_connection_closed(&tcp_on(6), h.now);
    assert!(
        requests(&out, "REGISTER").is_empty(),
        "not a tight reconnect loop"
    );
    assert!(
        events(&out)
            .iter()
            .any(|e| matches!(e, SipEvent::RegistrationFailed { .. }))
    );
    assert_eq!(requests(&h.advance(31_000), "REGISTER").len(), 1);
}

#[test]
fn a_pong_on_a_fresh_connection_does_not_prove_the_old_flow_alive() {
    let mut h = Harness::new();
    register_over(&mut h, tcp_account(), tcp_on(5));
    let out = h.advance(31_000);
    let pings: Vec<Peer> = sent(&out)
        .into_iter()
        .filter(|(_, s)| s == "\r\n\r\n")
        .map(|(p, _)| p)
        .collect();
    assert_eq!(pings.len(), 1);
    assert_eq!(
        pings[0].conn,
        Some(ConnId(5)),
        "the ping goes on the flow itself"
    );
    // A pong arrives, but on some other connection from the same address.
    h.recv_raw(b"\r\n", tcp_on(9));
    let out = h.advance(11_000);
    assert!(
        events(&out)
            .iter()
            .any(|e| matches!(e, SipEvent::OptionsFailed { .. }))
    );
    assert_eq!(requests(&out, "REGISTER").len(), 1);
}

#[test]
fn a_pong_on_the_flow_keeps_it() {
    let mut h = Harness::new();
    register_over(&mut h, tcp_account(), tcp_on(5));
    h.advance(31_000);
    h.recv_raw(b"\r\n", tcp_on(5));
    let out = h.advance(11_000);
    assert!(events(&out).is_empty(), "{out:?}");
}

// ---- re-review N7, N8: in-dialog sends follow the account's current flow ----

use aria_sip::testing::{ANSWER, in_dialog, responses, status};
use aria_sip::{CallId, Command, Uri};

/// A TLS Aria account registered on flow 7; a call arrives on 7 and is answered and
/// `ACK`ed; then 7 closes and the account re-registers on 8. Returns the call and its
/// `200 OK`.
fn call_then_flow_replaced(h: &mut Harness, invite_extra: &str) -> Option<(CallId, String)> {
    let first = register_over(h, tls_account(), tls_on(7));
    let user = contact_user(&first).unwrap_or_default();
    let out = h.recv_on(tls_on(7), &invite_to(&user, invite_extra, OFFER));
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
    h.recv_on(tls_on(7), &in_dialog("ACK", &ok, 101, "", ""));
    let out = h.stack.on_connection_closed(&tls_on(7), h.now);
    let again = only_request(&out, "REGISTER");
    h.recv_on(
        tls_on(8),
        &reply(&again, 200, "OK", &[("Expires", "600")], ""),
    );
    Some((call, ok))
}

fn sends_of(out: &[aria_sip::Output], method: &str) -> Vec<Peer> {
    sent(out)
        .into_iter()
        .filter(|(_, s)| s.starts_with(&format!("{method} ")))
        .map(|(p, _)| p)
        .collect()
}

#[test]
fn the_agents_bye_with_x_aria_result_goes_over_the_new_flow() {
    let mut h = Harness::new();
    let (call, _) = call_then_flow_replaced(&mut h, "").expect("a call");
    let out = h
        .cmd(Command::Hangup {
            call,
            headers: vec![(
                "X-Aria-Result".to_owned(),
                "transfer;label=events".to_owned(),
            )],
        })
        .expect("hangup");
    let byes = sends_of(&out, "BYE");
    assert_eq!(byes.len(), 1);
    assert_eq!(
        byes[0].conn,
        Some(ConnId(8)),
        "on the new flow, not the dead one"
    );
    let bye = only_request(&out, "BYE");
    assert_eq!(
        header(&bye, "X-Aria-Result").as_deref(),
        Some("transfer;label=events")
    );
}

#[test]
fn a_refer_after_the_flow_is_replaced_goes_over_the_new_flow() {
    let mut h = Harness::new();
    let (call, _) = call_then_flow_replaced(&mut h, "").expect("a call");
    let out = h
        .cmd(Command::Refer {
            call,
            target: Uri::sip_user("205", "pbx.example.com"),
            replaces: None,
        })
        .expect("refer");
    assert_eq!(sends_of(&out, "REFER")[0].conn, Some(ConnId(8)));
    let out = h.cmd(Command::Hold {
        call,
        sdp: ANSWER.replace('\n', "\r\n"),
    });
    // A REFER is in flight; hold is refused or sent, but never to the dead flow.
    if let Ok(out) = out {
        assert!(
            sends_of(&out, "INVITE")
                .iter()
                .all(|p| p.conn != Some(ConnId(7)))
        );
    }
    let out = h.cmd(Command::InfoDtmf { call, digit: '5' }).expect("info");
    assert_eq!(sends_of(&out, "INFO")[0].conn, Some(ConnId(8)));
}

#[test]
fn a_session_refresh_after_the_flow_is_replaced_goes_over_the_new_flow() {
    let mut h = Harness::new();
    call_then_flow_replaced(&mut h, "Session-Expires: 180;refresher=uas\n").expect("a call");
    let out = h.advance(91_000);
    let updates = sends_of(&out, "UPDATE");
    assert_ne!(updates, [] as [aria_sip::Peer; 0]);
    assert!(
        updates.iter().all(|p| p.conn == Some(ConnId(8))),
        "{updates:?}"
    );
}

#[test]
fn while_the_flow_is_being_replaced_a_bye_goes_to_the_registrar_not_a_dead_connection() {
    let mut h = Harness::new();
    let first = register_over(&mut h, tls_account(), tls_on(7));
    let user = contact_user(&first).unwrap_or_default();
    let out = h.recv_on(tls_on(7), &invite_to(&user, "", OFFER));
    let (call, _) = incoming(&out).expect("call");
    let out = h
        .cmd(Command::Answer {
            call,
            sdp: ANSWER.replace('\n', "\r\n"),
        })
        .expect("answer");
    let ok = responses(&out)
        .into_iter()
        .find(|r| status(r) == Some(200))
        .expect("200");
    h.recv_on(tls_on(7), &in_dialog("ACK", &ok, 101, "", ""));
    h.stack.on_connection_closed(&tls_on(7), h.now);
    let out = h
        .cmd(Command::Hangup {
            call,
            headers: vec![],
        })
        .expect("hangup");
    let byes = sends_of(&out, "BYE");
    assert_eq!(byes.len(), 1);
    assert_eq!(
        byes[0].conn, None,
        "the runtime opens or reuses a connection to the next hop"
    );
    assert_eq!(byes[0].addr, tls_peer().addr);
    assert_eq!(byes[0].server_name, tls_peer().server_name);
}

#[test]
fn an_undeliverable_bye_is_reported_not_billed_as_sent() {
    let mut h = Harness::new();
    let first = register_over(&mut h, tls_account(), tls_on(7));
    let user = contact_user(&first).unwrap_or_default();
    let out = h.recv_on(tls_on(7), &invite_to(&user, "", OFFER));
    let (call, _) = incoming(&out).expect("call");
    let out = h
        .cmd(Command::Answer {
            call,
            sdp: ANSWER.replace('\n', "\r\n"),
        })
        .expect("answer");
    let ok = responses(&out)
        .into_iter()
        .find(|r| status(r) == Some(200))
        .expect("200");
    h.recv_on(tls_on(7), &in_dialog("ACK", &ok, 101, "", ""));
    h.stack.on_connection_closed(&tls_on(7), h.now);
    h.cmd(Command::Hangup {
        call,
        headers: vec![],
    })
    .expect("hangup");
    // The connection to the registrar cannot be made.
    let out = h.stack.on_transport_error(&tls_peer(), h.now);
    let evs = events(&out);
    assert!(
        evs.iter().any(|e| matches!(e, SipEvent::RequestFailed { call: c, method } if *c == call && method == "BYE")),
        "{evs:?}"
    );
}

#[test]
fn a_keepalive_is_the_only_send_dropped_with_its_connection() {
    let mut h = Harness::new();
    register_over(&mut h, tcp_account(), tcp_on(5));
    let out = h.advance(31_000);
    let keepalives: Vec<_> = out
        .iter()
        .filter(|o| matches!(o, aria_sip::Output::Keepalive { .. }))
        .collect();
    assert_eq!(
        keepalives.len(),
        1,
        "a keepalive is marked as bound to its flow"
    );
}

#[test]
fn accounts_sharing_a_lost_flow_re_register_with_jitter() {
    let mut h = Harness::new();
    let mut ids = Vec::new();
    for i in 0..5 {
        let mut a = tcp_account();
        a.user = format!("10{i}");
        let (id, out) = h.add(a);
        let reg = only_request(&out, "REGISTER");
        h.recv_on(
            tcp_on(5),
            &reply(&reg, 200, "OK", &[("Expires", "600")], ""),
        );
        ids.push(id);
    }
    let out = h.stack.on_connection_closed(&tcp_on(5), h.now);
    assert!(
        requests(&out, "REGISTER").len() < 5,
        "not all in the same instant"
    );
    let mut at = Vec::new();
    for step in 1..=21 {
        let out = h.advance(100);
        for _ in requests(&out, "REGISTER") {
            at.push(step);
        }
    }
    let immediate = requests(&out, "REGISTER").len();
    assert_eq!(at.len() + immediate, 5, "all within 2 s: {at:?}");
    at.dedup();
    assert!(at.len() > 1, "spread out: {at:?}");
}
