//! REFER: blind transfer with NOTIFY sipfrag progress, refusal, and attended transfer
//! with Replaces.

use aria_sip::testing::{
    ANSWER, Harness, OFFER, account, answered_call, events, header, in_dialog, only_request,
    registered_user, reply, requests, statuses,
};
use aria_sip::{Command, SipEnd, SipEvent, Uri};

fn notify(ok: &str, cseq: u32, frag: &str, state: &str) -> String {
    in_dialog(
        "NOTIFY",
        ok,
        cseq,
        &format!(
            "Event: refer\nSubscription-State: {state}\nContent-Type: message/sipfrag;version=2.0\n"
        ),
        frag,
    )
}

#[test]
fn refer_notify_100_180_200_then_bye() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, ok) = answered_call(&mut h, &user).expect("call");
    let out = h
        .cmd(Command::Refer {
            call,
            target: Uri::sip_user("205", "pbx.example.com"),
            replaces: None,
        })
        .expect("refer");
    let refer = only_request(&out, "REFER");
    assert_eq!(
        header(&refer, "Refer-To").as_deref(),
        Some("<sip:205@pbx.example.com>")
    );
    assert!(header(&refer, "Referred-By").is_some_and(|r| r.contains("1099@pbx.example.com")));
    assert_eq!(header(&refer, "Call-ID"), header(&ok, "Call-ID"));
    // The 202 is reported: the PBX owns the transfer from here (a BYE from it before
    // any NOTIFY then means the transfer went through).
    let out = h.recv(&reply(&refer, 202, "Accepted", &[], ""));
    assert_eq!(events(&out), vec![SipEvent::ReferAccepted { call }]);

    let out = h.recv(&notify(
        &ok,
        102,
        "SIP/2.0 100 Trying\n",
        "active;expires=60",
    ));
    assert_eq!(statuses(&out), vec![200]);
    assert_eq!(
        events(&out),
        vec![SipEvent::ReferProgress { call, status: 100 }]
    );
    let out = h.recv(&notify(
        &ok,
        103,
        "SIP/2.0 180 Ringing\n",
        "active;expires=60",
    ));
    assert_eq!(
        events(&out),
        vec![SipEvent::ReferProgress { call, status: 180 }]
    );
    let out = h.recv(&notify(
        &ok,
        104,
        "SIP/2.0 200 OK\n",
        "terminated;reason=noresource",
    ));
    assert_eq!(statuses(&out), vec![200]);
    assert!(events(&out).contains(&SipEvent::ReferProgress { call, status: 200 }));
    let bye = only_request(&out, "BYE");
    let out = h.recv(&reply(&bye, 200, "OK", &[], ""));
    assert!(events(&out).contains(&SipEvent::Ended {
        call,
        reason: SipEnd::Transferred
    }));
}

#[test]
fn refer_notify_486_reports_failure() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, ok) = answered_call(&mut h, &user).expect("call");
    let out = h
        .cmd(Command::Refer {
            call,
            target: Uri::sip_user("205", "pbx.example.com"),
            replaces: None,
        })
        .expect("refer");
    let refer = only_request(&out, "REFER");
    h.recv(&reply(&refer, 202, "Accepted", &[], ""));
    let out = h.recv(&notify(
        &ok,
        102,
        "SIP/2.0 486 Busy Here\n",
        "terminated;reason=noresource",
    ));
    assert_eq!(
        events(&out),
        vec![SipEvent::ReferProgress { call, status: 486 }]
    );
    assert!(
        requests(&out, "BYE").is_empty(),
        "the caller stays with the agent"
    );
    // The call is still up: hold works.
    assert!(
        h.stack
            .command(
                Command::Hold {
                    call,
                    sdp: ANSWER.to_owned()
                },
                h.now
            )
            .is_ok()
    );
}

#[test]
fn refer_refused_405_reports_refused() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, _) = answered_call(&mut h, &user).expect("call");
    let out = h
        .cmd(Command::Refer {
            call,
            target: Uri::sip_user("205", "pbx.example.com"),
            replaces: None,
        })
        .expect("refer");
    let refer = only_request(&out, "REFER");
    let out = h.recv(&reply(&refer, 405, "Method Not Allowed", &[], ""));
    assert_eq!(
        events(&out),
        vec![SipEvent::ReferRefused { call, status: 405 }]
    );
    assert_eq!(requests(&out, "BYE"), [] as [std::string::String; 0]);
}

#[test]
fn refer_with_replaces_builds_correct_header() {
    let mut h = Harness::new();
    let (acct, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (caller, ok) = answered_call(&mut h, &user).expect("call");
    // Consult call to the human.
    let out = h
        .cmd(Command::Invite {
            account: acct,
            target: Uri::sip_user("201", "pbx.example.com"),
            sdp: ANSWER.replace('\n', "\r\n"),
            headers: vec![],
        })
        .expect("invite");
    let inv = only_request(&out, "INVITE");
    let consult = h.last_call().expect("consult");
    let out = h.recv(
        &reply(
            &inv,
            200,
            "OK",
            &[("Contact", "<sip:201@203.0.113.5>")],
            OFFER,
        )
        .replace(";tag=far2", ";tag=human-tag"),
    );
    assert!(
        events(&out)
            .iter()
            .any(|e| matches!(e, SipEvent::Answered { call, .. } if *call == consult))
    );
    let from_tag = header(&inv, "From")
        .and_then(|f| f.split(";tag=").nth(1).map(str::to_owned))
        .expect("our tag");
    let consult_call_id = header(&inv, "Call-ID").expect("call-id");

    let out = h
        .cmd(Command::Refer {
            call: caller,
            target: Uri::sip_user("201", "pbx.example.com"),
            replaces: Some(consult),
        })
        .expect("refer");
    let refer = only_request(&out, "REFER");
    let expected = format!(
        "<sip:201@pbx.example.com?Replaces={}%3Bto-tag%3Dhuman-tag%3Bfrom-tag%3D{}>",
        consult_call_id.replace('@', "%40"),
        from_tag
    );
    assert_eq!(header(&refer, "Refer-To"), Some(expected));
    assert_eq!(
        header(&refer, "Call-ID"),
        header(&ok, "Call-ID"),
        "sent on the caller's dialog"
    );

    // Replaces to a call that is not established is refused locally.
    let out = h
        .cmd(Command::Invite {
            account: acct,
            target: Uri::sip_user("202", "pbx.example.com"),
            sdp: ANSWER.to_owned(),
            headers: vec![],
        })
        .expect("invite");
    let _ = out;
    let ringing = h.last_call().expect("call");
    assert!(
        h.stack
            .command(
                Command::Refer {
                    call: caller,
                    target: Uri::sip_user("202", "pbx.example.com"),
                    replaces: Some(ringing)
                },
                h.now
            )
            .is_err()
    );
}

#[test]
fn incoming_refer_is_not_allowed() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (_, ok) = answered_call(&mut h, &user).expect("call");
    let out = h.recv(&in_dialog(
        "REFER",
        &ok,
        102,
        "Refer-To: <sip:666@evil.example>\n",
        "",
    ));
    assert_eq!(statuses(&out), vec![405]);
    assert_eq!(events(&out), [] as [aria_sip::SipEvent; 0]);
}

/// Found by the V7 interop run: Asterisk (PJSIP) answers a REFER with no Contact
/// "400 Missing Contact header", so every transfer fell back to the in-agent bridge. A
/// REFER can establish a dialog usage (its implicit subscription, RFC 3515), and RFC
/// 3261 §8.1.1.8 requires a Contact on such a request.
#[test]
fn refer_carries_the_agents_contact() {
    let mut h = Harness::new();
    let (_, user) = registered_user(&mut h, account("1099")).expect("registered");
    let (call, _ok) = answered_call(&mut h, &user).expect("call");
    let out = h
        .cmd(Command::Refer {
            call,
            target: Uri::sip_user("205", "pbx.example.com"),
            replaces: None,
        })
        .expect("refer");
    let refer = only_request(&out, "REFER");
    let contact = header(&refer, "Contact").expect("a Contact on the REFER");
    assert!(contact.contains(&format!("sip:{user}@")), "{contact}");
}
