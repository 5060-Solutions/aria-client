//! Review I7: no SDP (SRTP keys), caller numbers or names, flow variables or
//! caller-lookup payloads in any log line at any level, nor in any `Debug` output.

use std::sync::{Arc, Mutex};

use aria_sip::testing::{
    ANSWER, Harness, account, in_dialog, incoming, invite_to, registered_user, responses, status,
};
use aria_sip::{Command, PbxKind};
use base64::Engine;

const THEIR_KEY: &str = "WVNfX19zZW1jdGwgKCkgewkyMjA7fQp9CnVubGVzc3dlcnRlZA";
const OUR_KEY: &str = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlq";
const NUMBER: &str = "15551230001";
const NAME: &str = "Sarah Chen";
const LOOKUP_SECRET: &str = "Lookup Secret Person";
const FLOW_SECRET: &str = "flowsecretvalue";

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

fn offer() -> String {
    format!(
        "v=0\no=pbx 1 1 IN IP4 203.0.113.5\ns=-\nc=IN IP4 203.0.113.5\nt=0 0\nm=audio 12000 RTP/SAVP 0 101\na=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{THEIR_KEY}\na=rtpmap:0 PCMU/8000\na=sendrecv\n"
    )
}

fn answer() -> String {
    ANSWER
        .replace("RTP/AVP", "RTP/SAVP")
        .replace(
            "a=sendrecv",
            &format!("a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{OUR_KEY}\na=sendrecv"),
        )
        .replace('\n', "\r\n")
}

fn forbidden() -> [&'static str; 6] {
    [THEIR_KEY, OUR_KEY, NUMBER, NAME, LOOKUP_SECRET, FLOW_SECRET]
}

#[test]
fn no_sdp_keys_numbers_or_lookups_in_logs_or_debug() {
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);

    let mut h = Harness::new();
    let mut acct = account("1099");
    acct.pbx = PbxKind::Aria;
    let (_, user) = registered_user(&mut h, acct).expect("registered");
    let lookup = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(format!(r#"{{"name":"{LOOKUP_SECRET}"}}"#));
    let extra = format!(
        "X-Aria-Call-Id: 0b8f3a52-7c1e-4d7a-9a51-3f7f2a6c9e10\nX-Aria-Flow-Vars: note={FLOW_SECRET}\nX-Aria-Caller-Lookup: {lookup}\nDiversion: <sip:+{NUMBER}@pbx.example.com>\n"
    );
    let out = h.recv(&invite_to(&user, &extra, &offer()));
    let (call, info) = incoming(&out).expect("a call");
    // The data is there for V4 ...
    assert!(info.sdp.contains(THEIR_KEY));
    assert!(info.from_uri.contains(NUMBER));
    // ... but its Debug is redacted.
    let debug = format!("{info:?} {out:?}");
    for f in forbidden() {
        assert!(!debug.contains(f), "{f} in Debug: {debug}");
    }
    let out = h
        .cmd(Command::Answer {
            call,
            sdp: answer(),
        })
        .expect("answer");
    assert!(!format!("{out:?}").contains(OUR_KEY));
    let ok = responses(&out)
        .into_iter()
        .find(|r| status(r) == Some(200))
        .expect("200");
    h.recv(&in_dialog("ACK", &ok, 101, "", ""));
    // A re-INVITE with the key again, answered, then the far end hangs up.
    let out = h.recv(&in_dialog(
        "INVITE",
        &ok,
        102,
        "Content-Type: application/sdp\n",
        &offer(),
    ));
    assert!(!format!("{out:?}").contains(THEIR_KEY));
    h.cmd(Command::Answer {
        call,
        sdp: answer(),
    })
    .expect("answer re-invite");
    h.recv(&in_dialog("BYE", &ok, 103, "", ""));
    assert!(!format!("{:?}", h.log).contains(OUR_KEY));

    let logged = capture.0.lock().map_or_default(|v| v.clone());
    let logged = String::from_utf8_lossy(&logged);
    assert!(logged.contains("sip:"), "the stack logs at trace");
    for f in forbidden() {
        assert!(!logged.contains(f), "{f} in the logs:\n{logged}");
    }
}

#[test]
fn command_debug_leaves_out_transfer_targets() {
    let call = aria_sip::CallId::from_raw(1);
    let target = aria_sip::Uri::sip_user("+13035550199", "pbx.example.com");
    let cmds = [
        Command::Refer {
            call,
            target: target.clone(),
            replaces: None,
        },
        Command::Invite {
            account: aria_sip::testing::Harness::new().add(account("1099")).0,
            target,
            sdp: String::new(),
            headers: vec![],
        },
    ];
    for c in cmds {
        assert!(!format!("{c:?}").contains("3035550199"), "{c:?}");
    }
}
