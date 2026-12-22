//! INVITE as UAS and UAC, CANCEL, re-INVITE, session timers, glare, BYE, INFO DTMF,
//! OPTIONS, Aria's flow headers, and the inbound security rules.

use aria_sip::testing::{
    ANSWER, Harness, OFFER, account, answered_call, body, events, header, headers, in_dialog,
    incoming, invite_to, only_request, pbx, registered_user, reply, requests, responses, sent,
    status, statuses, udp,
};
use aria_sip::{CallId, Command, FlowResult, IpNet, SipEnd, SipEvent, Uri, aria_result_header};

/// An Aria account over TCP (X-Aria-* is read only over a connection-oriented
/// transport), registered; returns its contact user.
fn aria_over_tcp(h: &mut Harness) -> Option<(aria_sip::AccountId, String)> {
    let mut a = account("1099");
    a.pbx = aria_sip::PbxKind::Aria;
    a.transport = aria_sip::Transport::Tcp;
    let (id, out) = h.add(a);
    let reg = only_request(&out, "REGISTER");
    h.recv_on(
        aria_sip::testing::tcp_peer(),
        &reply(&reg, 200, "OK", &[("Expires", "600")], ""),
    );
    Some((id, aria_sip::testing::contact_user(&reg)?))
}

fn crlf(s: &str) -> String {
    s.replace('\n', "\r\n")
}

#[test]
fn invite_offer_opus_pcmu_pcma_te_passes_sdp_through() {
    let mut h = Harness::new();
    let (acct, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to(&user, "", OFFER));
    assert_eq!(statuses(&out), vec![100]);
    let (call, info) = incoming(&out).expect("incoming");
    assert!(
        events(&out)
            .iter()
            .any(|e| matches!(e, SipEvent::Incoming { account, .. } if *account == acct))
    );
    // The offer reaches V2 byte for byte (CRLF line ends as on the wire).
    assert_eq!(info.sdp, crlf(OFFER));
    assert_eq!(info.sip_call_id, "call-from-pbx-1@203.0.113.5");
    assert_eq!(info.from_uri, "sip:+15551230001@pbx.example.com");
    assert_eq!(info.from_display.as_deref(), Some("Sarah Chen"));
    assert_eq!(info.to_uri, "sip:1099@pbx.example.com");
    assert_eq!(info.request_user, user);

    let out = h
        .cmd(Command::Answer {
            call,
            sdp: crlf(ANSWER),
        })
        .expect("answer");
    let ok = responses(&out).into_iter().next().expect("200");
    assert_eq!(status(&ok), Some(200));
    assert_eq!(body(&ok), crlf(ANSWER));
    assert_eq!(
        header(&ok, "Content-Type").as_deref(),
        Some("application/sdp")
    );
    assert!(header(&ok, "To").is_some_and(|t| t.contains(";tag=")));
    assert!(header(&ok, "Contact").is_some_and(|c| c.contains(&user)));
}

#[test]
fn unsupported_codecs_rejected_488() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to(&user, "", &OFFER.replace("111 0 8 101", "18")));
    let (call, _) = incoming(&out).expect("incoming");
    let out = h.cmd(Command::Reject { call, code: 488 }).expect("reject");
    let rejected = responses(&out).into_iter().next().expect("488");
    assert_eq!(status(&rejected), Some(488));
    assert!(rejected.starts_with("SIP/2.0 488 Not Acceptable Here\r\n"));
    // The ACK for a non-2xx final ends the transaction quietly.
    let ack = format!(
        "ACK sip:{user}@192.0.2.10:5070 SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;branch=z9hG4bK-pbx-inv-1;rport
Max-Forwards: 70
From: {}
To: {}
Call-ID: call-from-pbx-1@203.0.113.5
CSeq: 101 ACK
Content-Length: 0

",
        header(&rejected, "From").unwrap_or_default(),
        header(&rejected, "To").unwrap_or_default(),
    );
    let out = h.recv(&ack);
    assert_eq!(sent(&out), [] as [(aria_sip::Peer, std::string::String); 0]);
    assert!(matches!(
        h.stack.command(
            Command::Answer {
                call,
                sdp: crlf(ANSWER)
            },
            h.now
        ),
        Err(aria_sip::SipError::UnknownCall)
    ));
}

#[test]
fn final_response_retransmitted_until_ack_on_udp() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to(&user, "", OFFER));
    let (call, _) = incoming(&out).expect("incoming");
    h.cmd(Command::Answer {
        call,
        sdp: crlf(ANSWER),
    })
    .expect("answer");
    // No ACK: the 200 goes again at T1, 2*T1, 4*T1 ...
    let out = h.advance(600);
    assert_eq!(statuses(&out), vec![200]);
    let out = h.advance(1_000);
    assert_eq!(statuses(&out), vec![200]);
    // The INVITE retransmitted gets the 200 again, not a new call.
    let out = h.recv(&invite_to(&user, "", OFFER));
    assert_eq!(statuses(&out), vec![200]);
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
    // 64*T1 with no ACK: the call is torn down with a BYE.
    let out = h.advance(40_000);
    let byes = requests(&out, "BYE");
    assert_ne!(byes, [] as [std::string::String; 0]);
    assert!(
        byes.iter().all(|b| b == &byes[0]),
        "one BYE, retransmitted on UDP"
    );
    assert!(events(&out).contains(&SipEvent::Ended {
        call,
        reason: SipEnd::AckTimeout
    }));
}

#[test]
fn incoming_cancel_gets_200_and_487() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let inv = invite_to(&user, "", OFFER);
    let out = h.recv(&inv);
    let (call, _) = incoming(&out).expect("incoming");
    let cancel = format!(
        "CANCEL sip:{user}@192.0.2.10:5070;transport=udp SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;branch=z9hG4bK-pbx-inv-1;rport
Max-Forwards: 70
From: \"Sarah Chen\" <sip:+15551230001@pbx.example.com>;tag=pbxtag1
To: <sip:1099@pbx.example.com>
Call-ID: call-from-pbx-1@203.0.113.5
CSeq: 101 CANCEL
Content-Length: 0

"
    );
    let out = h.recv(&cancel);
    let mut codes = statuses(&out);
    codes.sort_unstable();
    assert_eq!(codes, vec![200, 487]);
    assert_eq!(events(&out), vec![SipEvent::Cancelled { call }]);
}

/// The agent places a consult call, gives up while it rings, and the far end's 200
/// crosses the CANCEL: the agent ACKs it and hangs up with a BYE.
#[test]
fn cancel_racing_200_sends_ack_then_bye() {
    let mut h = Harness::new();
    let acct = h.registered(account("1099"));
    let out = h
        .cmd(Command::Invite {
            account: acct,
            target: Uri::parse("sip:201@pbx.example.com").expect("uri"),
            sdp: crlf(ANSWER),
            headers: vec![],
        })
        .expect("invite");
    let inv = only_request(&out, "INVITE");
    let call = h.last_call().expect("a call id");
    assert!(inv.starts_with("INVITE sip:201@pbx.example.com SIP/2.0\r\n"));
    assert_eq!(body(&inv), crlf(ANSWER));
    h.recv(&reply(
        &inv,
        180,
        "Ringing",
        &[("Contact", "<sip:201@203.0.113.5>")],
        "",
    ));
    let out = h
        .cmd(Command::Hangup {
            call,
            headers: vec![],
        })
        .expect("hangup");
    let cancel = only_request(&out, "CANCEL");
    assert_eq!(
        header(&cancel, "Via"),
        header(&inv, "Via"),
        "CANCEL shares the INVITE's branch"
    );
    assert_eq!(header(&cancel, "CSeq").as_deref(), Some("1 CANCEL"));
    // The 200 for the INVITE arrives anyway.
    let out = h.recv(&reply(
        &inv,
        200,
        "OK",
        &[("Contact", "<sip:201@203.0.113.5>")],
        OFFER,
    ));
    let all = sent(&out);
    let kinds: Vec<&str> = all
        .iter()
        .map(|(_, s)| s.split(' ').next().unwrap_or(""))
        .collect();
    assert_eq!(kinds, vec!["ACK", "BYE"]);
    let bye = &all[1].1;
    assert!(bye.starts_with("BYE sip:201@203.0.113.5 SIP/2.0"));
    let out = h.recv(&reply(bye, 200, "OK", &[], ""));
    assert!(events(&out).contains(&SipEvent::Ended {
        call,
        reason: SipEnd::LocalHangup
    }));
}

#[test]
fn uac_consult_invite_with_auth() {
    let mut h = Harness::new();
    let acct = h.registered(account("1099"));
    let out = h
        .cmd(Command::Invite {
            account: acct,
            target: Uri::parse("sip:201@pbx.example.com").expect("uri"),
            sdp: crlf(ANSWER),
            headers: vec![("X-Regular-Session".to_owned(), "s-1".to_owned())],
        })
        .expect("invite");
    let first = only_request(&out, "INVITE");
    assert_eq!(header(&first, "X-Regular-Session").as_deref(), Some("s-1"));
    let call = h.last_call().expect("call");
    let challenge = r#"Digest realm="pbx.example.com", nonce="abc", algorithm=MD5"#;
    let out = h.recv(&reply(
        &first,
        407,
        "Proxy Authentication Required",
        &[("Proxy-Authenticate", challenge)],
        "",
    ));
    // The 407 is ACKed on the first branch, and the INVITE goes again with credentials.
    let ack = only_request(&out, "ACK");
    assert_eq!(header(&ack, "Via"), header(&first, "Via"));
    let second = only_request(&out, "INVITE");
    assert_eq!(header(&second, "CSeq").as_deref(), Some("2 INVITE"));
    assert_eq!(header(&second, "Call-ID"), header(&first, "Call-ID"));
    assert!(header(&second, "Proxy-Authorization").is_some());
    let out = h.recv(&reply(
        &second,
        200,
        "OK",
        &[("Contact", "<sip:201@203.0.113.5>")],
        OFFER,
    ));
    assert_eq!(requests(&out, "ACK").len(), 1);
    assert!(events(&out).contains(&SipEvent::Answered {
        call,
        sdp: crlf(OFFER)
    }));
}

#[test]
fn uac_invite_rejected_reports_the_status() {
    let mut h = Harness::new();
    let acct = h.registered(account("1099"));
    let out = h
        .cmd(Command::Invite {
            account: acct,
            target: Uri::sip_user("201", "pbx.example.com"),
            sdp: crlf(ANSWER),
            headers: vec![],
        })
        .expect("invite");
    let inv = only_request(&out, "INVITE");
    let call = h.last_call().expect("call");
    let out = h.recv(&reply(&inv, 486, "Busy Here", &[], ""));
    assert_eq!(requests(&out, "ACK").len(), 1);
    assert!(events(&out).contains(&SipEvent::Ended {
        call,
        reason: SipEnd::Rejected { status: 486 }
    }));
}

#[test]
fn reinvite_hold_resume() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, ok) = answered_call(&mut h, &user).expect("call");
    let hold_sdp = crlf(&ANSWER.replace("a=sendrecv", "a=sendonly"));
    let out = h
        .cmd(Command::Hold {
            call,
            sdp: hold_sdp.clone(),
        })
        .expect("hold");
    let reinv = only_request(&out, "INVITE");
    assert!(
        reinv.starts_with("INVITE sip:pbx@203.0.113.5:5060 SIP/2.0"),
        "to the remote target"
    );
    assert_eq!(body(&reinv), hold_sdp);
    assert_eq!(header(&reinv, "Call-ID"), header(&ok, "Call-ID"));
    // In the dialog the agent is the UAS: From is the 200's To, and vice versa.
    assert_eq!(header(&reinv, "From"), header(&ok, "To"));
    assert_eq!(header(&reinv, "To"), header(&ok, "From"));
    let held = OFFER.replace("a=sendrecv", "a=recvonly");
    let out = h.recv(&reply(&reinv, 200, "OK", &[], &held));
    assert_eq!(requests(&out, "ACK").len(), 1);
    assert!(events(&out).contains(&SipEvent::Answered {
        call,
        sdp: crlf(&held)
    }));

    let out = h
        .cmd(Command::Resume {
            call,
            sdp: crlf(ANSWER),
        })
        .expect("resume");
    let resume = only_request(&out, "INVITE");
    let cseq = |m: &str| header(m, "CSeq").unwrap_or_default();
    assert_ne!(cseq(&resume), cseq(&reinv));
    h.recv(&reply(&resume, 200, "OK", &[], OFFER));

    // A re-INVITE from the far end goes to V2, and the agent's answer goes back.
    let out = h.recv(&in_dialog(
        "INVITE",
        &ok,
        102,
        "Content-Type: application/sdp\n",
        &held,
    ));
    assert_eq!(
        events(&out),
        vec![SipEvent::ReInvite {
            call,
            sdp: crlf(&held)
        }]
    );
    let out = h
        .cmd(Command::Answer {
            call,
            sdp: hold_sdp.clone(),
        })
        .expect("answer re-invite");
    let ok2 = responses(&out)
        .into_iter()
        .find(|r| status(r) == Some(200))
        .expect("200");
    assert_eq!(header(&ok2, "CSeq").as_deref(), Some("102 INVITE"));
    assert_eq!(body(&ok2), hold_sdp);
}

#[test]
fn session_timer_refresh_and_expiry() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    // The PBX asks for 120 s with itself (the UAC) as refresher.
    let out = h.recv(&invite_to(
        &user,
        "Session-Expires: 120;refresher=uac\nMin-SE: 90\n",
        OFFER,
    ));
    let (call, _) = incoming(&out).expect("incoming");
    let out = h
        .cmd(Command::Answer {
            call,
            sdp: crlf(ANSWER),
        })
        .expect("answer");
    let ok = responses(&out).into_iter().next().expect("200");
    assert_eq!(
        header(&ok, "Session-Expires").as_deref(),
        Some("120;refresher=uac")
    );
    assert!(header(&ok, "Require").is_some_and(|r| r.contains("timer")));
    h.recv(&in_dialog("ACK", &ok, 101, "", ""));
    // The PBX refreshes at 60 s with an UPDATE; the timer restarts.
    h.advance(60_000);
    let out = h.recv(&in_dialog(
        "UPDATE",
        &ok,
        102,
        "Session-Expires: 120;refresher=uac\n",
        "",
    ));
    let upd_ok = responses(&out).into_iter().next().expect("200 to UPDATE");
    assert_eq!(status(&upd_ok), Some(200));
    assert_eq!(
        header(&upd_ok, "Session-Expires").as_deref(),
        Some("120;refresher=uac")
    );
    assert!(
        events(&out).is_empty(),
        "a refresh without SDP is not V2's business"
    );
    // Then it stops refreshing. At 120 - min(32, 120/3) = 88 s after the refresh the
    // agent ends the call.
    assert_eq!(
        requests(&h.advance(87_000), "BYE"),
        [] as [std::string::String; 0]
    );
    let out = h.advance(2_000);
    let byes = requests(&out, "BYE");
    assert!(!byes.is_empty() && byes.iter().all(|b| b == &byes[0]));
    assert!(events(&out).contains(&SipEvent::Ended {
        call,
        reason: SipEnd::SessionExpired
    }));
}

#[test]
fn session_timer_agent_refreshes_when_it_is_the_refresher() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to(
        &user,
        "Session-Expires: 180;refresher=uas\n",
        OFFER,
    ));
    let (call, _) = incoming(&out).expect("incoming");
    let out = h
        .cmd(Command::Answer {
            call,
            sdp: crlf(ANSWER),
        })
        .expect("answer");
    let ok = responses(&out).into_iter().next().expect("200");
    assert_eq!(
        header(&ok, "Session-Expires").as_deref(),
        Some("180;refresher=uas")
    );
    h.recv(&in_dialog("ACK", &ok, 101, "", ""));
    assert_eq!(
        requests(&h.advance(89_000), "UPDATE"),
        [] as [std::string::String; 0]
    );
    let out = h.advance(2_000);
    // The PBX allows UPDATE, so the refresh is an UPDATE without a body.
    let upd = requests(&out, "UPDATE")
        .into_iter()
        .next()
        .expect("an UPDATE");
    assert!(header(&upd, "Session-Expires").is_some_and(|s| s.starts_with("180")));
    assert_eq!(body(&upd), "");
    let _ = call;
}

#[test]
fn glare_491_retries_with_backoff() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, _) = answered_call(&mut h, &user).expect("call");
    let out = h
        .cmd(Command::Hold {
            call,
            sdp: crlf(ANSWER),
        })
        .expect("hold");
    let first = only_request(&out, "INVITE");
    let out = h.recv(&reply(&first, 491, "Request Pending", &[], ""));
    assert_eq!(requests(&out, "ACK").len(), 1);
    assert!(requests(&out, "INVITE").is_empty(), "not at once");
    // The agent does not own the Call-ID (the PBX made it), so it waits 0-2 s.
    let out = h.advance(2_100);
    let retry = only_request(&out, "INVITE");
    assert_eq!(body(&retry), crlf(ANSWER));
    assert_ne!(header(&retry, "CSeq"), header(&first, "CSeq"));
}

#[test]
fn incoming_reinvite_while_ours_is_pending_gets_491() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, ok) = answered_call(&mut h, &user).expect("call");
    h.cmd(Command::Hold {
        call,
        sdp: crlf(ANSWER),
    })
    .expect("hold");
    let out = h.recv(&in_dialog(
        "INVITE",
        &ok,
        102,
        "Content-Type: application/sdp\n",
        OFFER,
    ));
    assert_eq!(statuses(&out), vec![491]);
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
}

// BYE in every state (the plan's `bye_in_every_state`), one test per state.

#[test]
fn bye_in_every_state_hangup_while_ringing_refuses_the_call() {
    // Ringing (UAS, not answered): hangup refuses the call.
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to(&user, "", OFFER));
    let (call, _) = incoming(&out).expect("incoming");
    let out = h
        .cmd(Command::Hangup {
            call,
            headers: vec![],
        })
        .expect("hangup");
    assert_eq!(statuses(&out), vec![480]);
}

#[test]
fn bye_in_every_state_hangup_before_the_ack_waits_for_it() {
    // Answered but not yet ACKed: the BYE waits for the ACK.
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to(&user, "", OFFER));
    let (call, _) = incoming(&out).expect("incoming");
    let out = h
        .cmd(Command::Answer {
            call,
            sdp: crlf(ANSWER),
        })
        .expect("answer");
    let ok = responses(&out).remove(0);
    let out = h
        .cmd(Command::Hangup {
            call,
            headers: vec![],
        })
        .expect("hangup");
    assert_eq!(requests(&out, "BYE"), [] as [std::string::String; 0]);
    let out = h.recv(&in_dialog("ACK", &ok, 101, "", ""));
    assert_eq!(requests(&out, "BYE").len(), 1);
}

#[test]
fn bye_in_every_state_hangup_when_confirmed_sends_bye() {
    // Confirmed: BYE at once, and the call ends on its 200.
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, _) = answered_call(&mut h, &user).expect("call");
    let out = h
        .cmd(Command::Hangup {
            call,
            headers: vec![],
        })
        .expect("hangup");
    let bye = only_request(&out, "BYE");
    let out = h.recv(&reply(&bye, 200, "OK", &[], ""));
    assert_eq!(
        events(&out),
        vec![SipEvent::Ended {
            call,
            reason: SipEnd::LocalHangup
        }]
    );
}

#[test]
fn bye_in_every_state_unanswered_bye_still_ends_the_call() {
    // Confirmed, BYE never answered: the call still ends (after Timer F).
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, _) = answered_call(&mut h, &user).expect("call");
    h.cmd(Command::Hangup {
        call,
        headers: vec![],
    })
    .expect("hangup");
    let out = h.advance(33_000);
    assert!(events(&out).contains(&SipEvent::Ended {
        call,
        reason: SipEnd::LocalHangup
    }));
}

#[test]
fn bye_in_every_state_far_end_bye_and_its_retransmission() {
    // The far end hangs up.
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, ok) = answered_call(&mut h, &user).expect("call");
    let out = h.recv(&in_dialog("BYE", &ok, 102, "", ""));
    assert_eq!(statuses(&out), vec![200]);
    assert_eq!(
        events(&out),
        vec![SipEvent::Ended {
            call,
            reason: SipEnd::RemoteHangup
        }]
    );
    // A retransmitted BYE gets the same 200 and no second event.
    let out = h.recv(&in_dialog("BYE", &ok, 102, "", ""));
    assert_eq!(statuses(&out), vec![200]);
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
    // A BYE for a dialog that is gone: 481.
    let out = h.recv(&in_dialog("BYE", &ok, 103, "", ""));
    assert_eq!(statuses(&out), vec![481]);
}

#[test]
fn bye_in_every_state_hangup_before_any_provisional_cancels_after_one() {
    // Hangup on a UAC call before any provisional: CANCEL waits for one.
    let mut h = Harness::new();
    let acct = h.registered(account("1099"));
    let out = h
        .cmd(Command::Invite {
            account: acct,
            target: Uri::sip_user("201", "pbx.example.com"),
            sdp: crlf(ANSWER),
            headers: vec![],
        })
        .expect("invite");
    let inv = only_request(&out, "INVITE");
    let call = h.last_call().expect("call");
    let out = h
        .cmd(Command::Hangup {
            call,
            headers: vec![],
        })
        .expect("hangup");
    assert_eq!(requests(&out, "CANCEL"), [] as [std::string::String; 0]);
    let out = h.recv(&reply(&inv, 100, "Trying", &[], ""));
    assert_eq!(requests(&out, "CANCEL").len(), 1);
    let out = h.recv(&reply(&inv, 487, "Request Terminated", &[], ""));
    assert_eq!(requests(&out, "ACK").len(), 1);
    assert!(events(&out).contains(&SipEvent::Ended {
        call,
        reason: SipEnd::LocalHangup
    }));
}

#[test]
fn aria_result_header_on_bye() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, _) = answered_call(&mut h, &user).expect("call");
    let result = FlowResult::transfer("sales").expect("valid label");
    let (name, value) = aria_result_header(&result);
    assert_eq!(
        (name.as_str(), value.as_str()),
        ("X-Aria-Result", "transfer;label=sales")
    );
    assert_eq!(aria_result_header(&FlowResult::Done).1, "done");
    assert_eq!(aria_result_header(&FlowResult::Failed).1, "failed");
    assert!(FlowResult::transfer("Sales Team").is_none());
    assert!(FlowResult::transfer("").is_none());
    assert!(FlowResult::transfer(&"a".repeat(33)).is_none());
    let out = h
        .cmd(Command::Hangup {
            call,
            headers: vec![(name, value)],
        })
        .expect("hangup");
    let bye = only_request(&out, "BYE");
    assert_eq!(
        header(&bye, "X-Aria-Result").as_deref(),
        Some("transfer;label=sales")
    );
}

#[test]
fn hangup_header_with_crlf_is_refused() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, _) = answered_call(&mut h, &user).expect("call");
    let bad = h.stack.command(
        Command::Hangup {
            call,
            headers: vec![("X-Aria-Result".to_owned(), "done\r\nBYE: x".to_owned())],
        },
        h.now,
    );
    assert!(matches!(bad, Err(aria_sip::SipError::BadHeader(_))));
}

#[test]
fn aria_flow_headers_parsed_and_capped() {
    let mut h = Harness::new();
    let (_, user) = aria_over_tcp(&mut h).expect("registered");
    let lookup = r#"{"name":"Sarah Chen","vip":true}"#;
    let lookup_b64 = base64_url(lookup.as_bytes());
    let extra = format!(
        "X-Aria-Call-Id: 0b8f3a52-7c1e-4d7a-9a51-3f7f2a6c9e10\nX-Aria-Flow-Vars: lang=es&dept=events&note=table%20for%20six\nX-Aria-Caller-Lookup: {lookup_b64}\n"
    );
    let out = h.recv_on(
        aria_sip::testing::tcp_peer(),
        &invite_to(&user, &extra, OFFER),
    );
    let (_, info) = incoming(&out).expect("incoming");
    assert_eq!(
        info.flow.aria_call_id.as_deref(),
        Some("0b8f3a52-7c1e-4d7a-9a51-3f7f2a6c9e10")
    );
    assert_eq!(info.flow.vars.get("lang").map(String::as_str), Some("es"));
    assert_eq!(
        info.flow.vars.get("note").map(String::as_str),
        Some("table for six")
    );
    assert_eq!(
        info.flow.caller_lookup,
        Some(serde_json::json!({"name": "Sarah Chen", "vip": true}))
    );
    assert!(!info.flow.truncated);

    // Over 2048 bytes: the variables that fit are kept and the set is marked truncated.
    let mut h = Harness::new();
    let (_, user) = aria_over_tcp(&mut h).expect("registered");
    let vars: Vec<String> = (0..300).map(|i| format!("k{i}=v{i}")).collect();
    let big = vars.join("&");
    assert!(big.len() > 2048);
    let huge_lookup = base64_url(format!("{{\"pad\":\"{}\"}}", "x".repeat(3000)).as_bytes());
    let out = h.recv_on(aria_sip::testing::tcp_peer(), &invite_to(
        &user,
        &format!("X-Aria-Flow-Vars: {big}\nX-Aria-Caller-Lookup: {huge_lookup}\nX-Aria-Call-Id: not a uuid\n"),
        OFFER,
    ));
    let (_, info) = incoming(&out).expect("incoming");
    assert!(info.flow.truncated);
    assert!(!info.flow.vars.is_empty());
    let kept: usize = info
        .flow
        .vars
        .iter()
        .map(|(k, v)| k.len() + v.len() + 2)
        .sum();
    assert!(kept <= 2048 + 1);
    assert_eq!(
        info.flow.caller_lookup, None,
        "an oversized lookup is dropped"
    );
    assert_eq!(
        info.flow.aria_call_id, None,
        "a malformed call id is dropped"
    );

    // Aria's own truncation marker is honoured.
    let mut h = Harness::new();
    let (_, user) = aria_over_tcp(&mut h).expect("registered");
    let out = h.recv_on(
        aria_sip::testing::tcp_peer(),
        &invite_to(
            &user,
            "X-Aria-Flow-Vars: a=1\nX-Aria-Flow-Vars-Truncated: 1\n",
            OFFER,
        ),
    );
    let (_, info) = incoming(&out).expect("incoming");
    assert!(info.flow.truncated);
}

#[test]
fn flow_vars_with_crlf_are_dropped() {
    let mut h = Harness::new();
    let (_, user) = aria_over_tcp(&mut h).expect("registered");
    let out = h.recv_on(aria_sip::testing::tcp_peer(), &invite_to(
        &user,
        "X-Aria-Flow-Vars: good=yes&evil=a%0D%0AX-Injected%3A%201&nul=%00&bad%0Akey=1&ok2=fine\n",
        OFFER,
    ));
    let (_, info) = incoming(&out).expect("incoming");
    let keys: Vec<&str> = info.flow.vars.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["good", "ok2"]);
}

#[test]
fn diversion_and_history_info_parsed() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to(
        &user,
        "Diversion: <sip:+13035550100@pbx.example.com>;reason=no-answer;counter=1\nHistory-Info: <sip:+13035550100@pbx.example.com>;index=1\nHistory-Info: <sip:1099@pbx.example.com;cause=408>;index=1.1\n",
        OFFER,
    ));
    let (_, info) = incoming(&out).expect("incoming");
    assert_eq!(
        info.diversion.as_deref(),
        Some("sip:+13035550100@pbx.example.com")
    );
    assert_eq!(
        info.history_info,
        vec![
            "sip:+13035550100@pbx.example.com".to_owned(),
            "sip:1099@pbx.example.com;cause=408".to_owned()
        ]
    );

    // History-Info alone (no Diversion): the first entry is the number dialled.
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to(
        &user,
        "History-Info: <sip:+13035550100@pbx.example.com>;index=1, <sip:1099@pbx.example.com>;index=1.1\n",
        OFFER,
    ));
    let (_, info) = incoming(&out).expect("incoming");
    assert_eq!(
        info.diversion.as_deref(),
        Some("sip:+13035550100@pbx.example.com")
    );
}

#[test]
fn info_dtmf_parsed() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, ok) = answered_call(&mut h, &user).expect("call");
    let out = h.recv(&in_dialog(
        "INFO",
        &ok,
        102,
        "Content-Type: application/dtmf-relay\n",
        "Signal=5\nDuration=160\n",
    ));
    assert_eq!(statuses(&out), vec![200]);
    assert_eq!(events(&out), vec![SipEvent::Dtmf { call, digit: '5' }]);
    let out = h.recv(&in_dialog(
        "INFO",
        &ok,
        103,
        "Content-Type: application/dtmf-relay\n",
        "Signal= #\nDuration= 250\n",
    ));
    assert_eq!(events(&out), vec![SipEvent::Dtmf { call, digit: '#' }]);
    let out = h.recv(&in_dialog(
        "INFO",
        &ok,
        104,
        "Content-Type: application/dtmf\n",
        "*",
    ));
    assert_eq!(events(&out), vec![SipEvent::Dtmf { call, digit: '*' }]);
    let out = h.recv(&in_dialog(
        "INFO",
        &ok,
        105,
        "Content-Type: application/dtmf-relay\n",
        "Signal=Z\n",
    ));
    assert_eq!(statuses(&out), vec![400]);
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
    let out = h.recv(&in_dialog(
        "INFO",
        &ok,
        106,
        "Content-Type: application/media_control+xml\n",
        "<x/>",
    ));
    assert_eq!(statuses(&out), vec![415]);

    // And out: INFO with application/dtmf-relay.
    let out = h.cmd(Command::InfoDtmf { call, digit: '1' }).expect("info");
    let info = only_request(&out, "INFO");
    assert_eq!(
        header(&info, "Content-Type").as_deref(),
        Some("application/dtmf-relay")
    );
    assert_eq!(body(&info), "Signal=1\r\nDuration=160\r\n");
    assert!(
        h.stack
            .command(Command::InfoDtmf { call, digit: 'x' }, h.now)
            .is_err()
    );
}

#[test]
fn options_answered() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let opt = format!(
        "OPTIONS sip:{user}@192.0.2.10:5070 SIP/2.0
Via: SIP/2.0/UDP 203.0.113.5:5060;branch=z9hG4bK-q1;rport
Max-Forwards: 70
From: <sip:qualify@pbx.example.com>;tag=q1
To: <sip:{user}@192.0.2.10:5070>
Call-ID: qualify-1
CSeq: 1 OPTIONS
Content-Length: 0

"
    );
    let out = h.recv(&opt);
    let ok = responses(&out).remove(0);
    assert_eq!(status(&ok), Some(200));
    assert!(header(&ok, "Allow").is_some_and(|a| a.contains("INVITE") && a.contains("INFO")));
    assert!(header(&ok, "Supported").is_some_and(|s| s.contains("timer")));
}

#[test]
fn invite_to_unknown_request_user_gets_404_and_no_event() {
    let mut h = Harness::new();
    registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to("someone-else", "", OFFER));
    assert_eq!(statuses(&out), vec![404]);
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
}

#[test]
fn invite_from_untrusted_source_ip_dropped_silently() {
    let mut h = Harness::new();
    let mut acct = account("1099");
    acct.trusted_sources = vec![IpNet::parse("203.0.113.0/28").expect("net")];
    let (_, user) = registered_user(&mut h, acct).expect("registered");
    // A scanner aims straight at the agent's contact.
    let out = h.recv_on(udp("198.51.100.66:5060"), &invite_to(&user, "", OFFER));
    assert!(out.is_empty(), "no response and no event: {out:#?}");
    // OPTIONS (a scanner's favourite) too.
    let out = h.recv_on(
        udp("198.51.100.66:5060"),
        &invite_to(&user, "", OFFER).replace("INVITE", "OPTIONS"),
    );
    assert_eq!(out, [] as [aria_sip::Output; 0]);
    // From inside the trusted net it is a call.
    let out = h.recv_on(udp("203.0.113.9:5060"), &invite_to(&user, "", OFFER));
    assert!(incoming(&out).is_some());
}

#[test]
fn without_trusted_sources_only_the_registrar_may_call() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv_on(udp("198.51.100.66:5060"), &invite_to(&user, "", OFFER));
    assert_eq!(out, [] as [aria_sip::Output; 0]);
    let out = h.recv_on(pbx(), &invite_to(&user, "", OFFER));
    assert!(incoming(&out).is_some());
}

#[test]
fn in_dialog_bye_with_wrong_tag_gets_481() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (_, ok) = answered_call(&mut h, &user).expect("call");
    let forged = in_dialog("BYE", &ok, 102, "", "").replace("tag=pbxtag1", "tag=guess");
    let out = h.recv(&forged);
    assert_eq!(statuses(&out), vec![481]);
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
}

#[test]
fn unknown_call_commands_fail() {
    let mut h = Harness::new();
    let ghost = CallId::from_raw(9_999);
    assert!(
        h.stack
            .command(
                Command::Hangup {
                    call: ghost,
                    headers: vec![]
                },
                h.now
            )
            .is_err()
    );
    let _ = headers("", "x");
}

fn base64_url(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

// ---- review fixes ----

#[test]
fn an_invite_nobody_answers_is_refused_after_a_minute() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h.recv(&invite_to(&user, "", OFFER));
    let (call, _) = incoming(&out).expect("incoming");
    assert_eq!(statuses(&h.advance(59_000)), [] as [u16; 0]);
    let out = h.advance(2_000);
    assert!(statuses(&out).contains(&480));
    assert!(events(&out).contains(&SipEvent::Ended {
        call,
        reason: SipEnd::Timeout
    }));
    assert_eq!(h.stack.call_count(), 0);
}

const REG_CHALLENGE: &str =
    r#"Digest realm="pbx.example.com", nonce="r1", algorithm=MD5, qop="auth""#;

/// Registers through a qop challenge, so the registrar's realm and qop are known.
fn challenged_registration(h: &mut Harness) -> aria_sip::AccountId {
    let (id, out) = h.add(account("1099"));
    let first = only_request(&out, "REGISTER");
    let out = h.recv(&reply(
        &first,
        401,
        "Unauthorized",
        &[("WWW-Authenticate", REG_CHALLENGE)],
        "",
    ));
    let second = only_request(&out, "REGISTER");
    h.recv(&reply(&second, 200, "OK", &[("Expires", "600")], ""));
    id
}

fn consult(h: &mut Harness, acct: aria_sip::AccountId) -> Option<(CallId, String)> {
    let out = h
        .cmd(Command::Invite {
            account: acct,
            target: Uri::sip_user("201", "pbx.example.com"),
            sdp: crlf(ANSWER),
            headers: vec![],
        })
        .ok()?;
    Some((h.last_call()?, only_request(&out, "INVITE")))
}

#[test]
fn a_consult_challenge_from_another_realm_is_not_answered() {
    let mut h = Harness::new();
    let acct = challenged_registration(&mut h);
    let (call, inv) = consult(&mut h, acct).expect("consult");
    let evil = r#"Digest realm="evil.example", nonce="x", algorithm=MD5, qop="auth""#;
    let out = h.recv(&reply(
        &inv,
        407,
        "Proxy Authentication Required",
        &[("Proxy-Authenticate", evil)],
        "",
    ));
    assert!(
        requests(&out, "INVITE").is_empty(),
        "no digest for an attacker's realm"
    );
    assert!(events(&out).contains(&SipEvent::Ended {
        call,
        reason: SipEnd::Rejected { status: 407 }
    }));
}

#[test]
fn a_consult_challenge_downgraded_to_no_qop_is_not_answered() {
    let mut h = Harness::new();
    let acct = challenged_registration(&mut h);
    let (call, inv) = consult(&mut h, acct).expect("consult");
    let downgraded = r#"Digest realm="pbx.example.com", nonce="x", algorithm=MD5"#;
    let out = h.recv(&reply(
        &inv,
        407,
        "Proxy Authentication Required",
        &[("Proxy-Authenticate", downgraded)],
        "",
    ));
    assert_eq!(requests(&out, "INVITE"), [] as [std::string::String; 0]);
    assert!(events(&out).contains(&SipEvent::Ended {
        call,
        reason: SipEnd::Rejected { status: 407 }
    }));
    // The registrar's own realm with qop is answered.
    let (_, inv) = consult(&mut h, acct).expect("consult");
    let out = h.recv(&reply(
        &inv,
        407,
        "Proxy Authentication Required",
        &[("Proxy-Authenticate", REG_CHALLENGE)],
        "",
    ));
    assert_eq!(requests(&out, "INVITE").len(), 1);
}

#[test]
fn calls_per_account_are_capped() {
    let mut h = Harness::with_limits(aria_sip::Limits {
        max_calls_per_account: 1,
        ..aria_sip::Limits::default()
    });
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (_, other) = registered_user(&mut h, account("2002")).expect("registered");
    let first = h.recv(&invite_to(&user, "", OFFER));
    assert!(incoming(&first).is_some());
    let second = invite_to(&user, "", OFFER)
        .replace("call-from-pbx-1", "c2")
        .replace("pbx-inv-1", "pbx-inv-2");
    assert_eq!(statuses(&h.recv(&second)), vec![486]);
    // Another venue is not affected.
    let third = invite_to(&other, "", OFFER)
        .replace("call-from-pbx-1", "c3")
        .replace("pbx-inv-1", "pbx-inv-3");
    assert!(incoming(&h.recv(&third)).is_some());
}

/// A 2xx the agent then refuses (its SDP is unusable: SRTP required and no key) is
/// acknowledged by the stack before the agent hears of it, and its hang-up is a `BYE`
/// (RFC 3261 §13.2.2.4): the dialog never stays up on the PBX.
#[test]
fn a_refused_2xx_is_acked_then_byed() {
    let mut h = Harness::new();
    let acct = h.registered(account("1099"));
    let out = h
        .cmd(Command::Invite {
            account: acct,
            target: Uri::parse("sip:201@pbx.example.com").expect("uri"),
            sdp: crlf(ANSWER),
            headers: Vec::new(),
        })
        .expect("invite");
    let invite = only_request(&out, "INVITE");
    let call = h.last_call().expect("call");
    let out = h.recv(&reply(
        &invite,
        200,
        "OK",
        &[("Contact", "<sip:201@203.0.113.5>")],
        OFFER,
    ));
    assert_eq!(
        requests(&out, "ACK").len(),
        1,
        "ACKed before the agent decides"
    );
    let out = h
        .cmd(Command::Hangup {
            call,
            headers: Vec::new(),
        })
        .expect("hangup");
    let bye = only_request(&out, "BYE");
    assert_eq!(header(&bye, "Call-ID"), header(&invite, "Call-ID"));
}

/// A provisional answer above 100 is passed on, with the SDP it may carry.
#[test]
fn provisional_responses_to_our_invite_are_reported() {
    let mut h = Harness::new();
    let (acct, _) = registered_user(&mut h, account("1099")).expect("registered");
    let out = h
        .cmd(Command::Invite {
            account: acct,
            target: Uri::sip_user("201", "pbx.example.com"),
            sdp: crlf(OFFER),
            headers: vec![],
        })
        .expect("invite");
    let inv = only_request(&out, "INVITE");
    let call = h.last_call().expect("call");
    let sdp_type = [("Content-Type", "application/sdp")];
    let trying = h.recv(&reply(&inv, 100, "Trying", &[], ""));
    assert_eq!(events(&trying), [] as [SipEvent; 0]);
    let ringing = h.recv(&reply(&inv, 180, "Ringing", &[], ""));
    assert_eq!(
        events(&ringing),
        vec![SipEvent::Progress {
            call,
            status: 180,
            sdp: None
        }]
    );
    let early = h.recv(&reply(&inv, 183, "Session Progress", &sdp_type, ANSWER));
    assert_eq!(
        events(&early),
        vec![SipEvent::Progress {
            call,
            status: 183,
            sdp: Some(crlf(ANSWER))
        }]
    );
}
