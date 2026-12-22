use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use aria_media::{Codec, LocalMedia, SdpError, SrtpPolicy, accept_answer, answer_sdp, offer_sdp};
use proptest::prelude::*;

const ME: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7));

fn local() -> LocalMedia {
    LocalMedia::new(ME, 32_000)
}

fn offer(proto: &str, pts: &str, extra: &str) -> String {
    format!(
        "v=0\r\no=pbx 1 1 IN IP4 198.51.100.4\r\ns=-\r\nc=IN IP4 198.51.100.4\r\nt=0 0\r\n\
         m=audio 40000 {proto} {pts}\r\n{extra}a=sendrecv\r\n"
    )
}

const MAPS: &str = "a=rtpmap:0 PCMU/8000\r\na=rtpmap:8 PCMA/8000\r\na=rtpmap:96 opus/48000/2\r\n\
                    a=rtpmap:9 G722/8000\r\na=rtpmap:18 G729/8000\r\n\
                    a=rtpmap:101 telephone-event/8000\r\na=fmtp:101 0-16\r\n";
const CRYPTO: &str =
    "a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:WVNfX19zZW1jdGwgKCkgewkyMjA7fQp9CnVubGVz\r\n";

#[test]
fn answer_prefers_opus_then_pcmu_then_pcma() {
    let (_, n) = answer_sdp(
        &offer("RTP/AVP", "8 0 96 101", MAPS),
        &local(),
        SrtpPolicy::Optional,
    )
    .unwrap();
    assert_eq!(
        (n.codec, n.payload_type),
        (Codec::Opus, 96),
        "Opus on the offer's dynamic PT"
    );
    let (_, n) = answer_sdp(
        &offer("RTP/AVP", "8 0 101", MAPS),
        &local(),
        SrtpPolicy::Optional,
    )
    .unwrap();
    assert_eq!(n.codec, Codec::Pcmu, "our order, not the offerer's");
    let (_, n) = answer_sdp(
        &offer("RTP/AVP", "8 101", MAPS),
        &local(),
        SrtpPolicy::Optional,
    )
    .unwrap();
    assert_eq!(n.codec, Codec::Pcma);
    assert_eq!(
        n.remote,
        SocketAddr::new("198.51.100.4".parse().unwrap(), 40000)
    );
    assert_eq!(n.ptime_ms, 20);
}

/// ★ rtp-engine's G.729 is not ITU-T G.729: a call on it would carry noise
/// both ways, and the agent's VAD and STT would hear garbage. A G.729-only
/// offer is refused with 488; one that also has a real codec gets that.
#[test]
fn a_g729_only_offer_is_refused_with_488() {
    let result = answer_sdp(
        &offer("RTP/AVP", "18 101", MAPS),
        &local(),
        SrtpPolicy::Optional,
    );
    assert_eq!(result.err(), Some(SdpError::NoCommonCodec));
    assert_eq!(SdpError::NoCommonCodec.sip_status(), 488);
    let bare = answer_sdp(&offer("RTP/AVP", "18", ""), &local(), SrtpPolicy::Optional);
    assert_eq!(
        bare.err(),
        Some(SdpError::NoCommonCodec),
        "static PT 18 without an rtpmap too"
    );
    let (_, n) = answer_sdp(
        &offer("RTP/AVP", "18 8", MAPS),
        &local(),
        SrtpPolicy::Optional,
    )
    .unwrap();
    assert_eq!(n.codec, Codec::Pcma);
}

#[test]
fn accepts_g722_offers_never_offers_it_nor_g729() {
    let (_, n) = answer_sdp(
        &offer("RTP/AVP", "18 9", MAPS),
        &local(),
        SrtpPolicy::Optional,
    )
    .unwrap();
    assert_eq!(n.codec, Codec::G722);

    let (ours, _) = offer_sdp(&local(), SrtpPolicy::Optional).unwrap();
    assert!(
        ours.contains("m=audio 32000 RTP/AVP 111 0 8 101\r\n"),
        "{ours}"
    );
    assert!(ours.contains("a=rtpmap:111 opus/48000/2\r\n"));
    assert!(!ours.contains("G729") && !ours.contains("G722"));
    assert!(ours.contains("a=ptime:20\r\n"));
}

#[test]
fn no_common_codec_is_error() {
    let result = answer_sdp(
        &offer("RTP/AVP", "97", "a=rtpmap:97 speex/16000\r\n"),
        &local(),
        SrtpPolicy::Optional,
    );
    assert_eq!(result.err(), Some(SdpError::NoCommonCodec));
    // 488 Not Acceptable Here is what the UA answers with.
    assert_eq!(SdpError::NoCommonCodec.sip_status(), 488);
}

#[test]
fn te_payload_type_mirrored() {
    let maps = "a=rtpmap:0 PCMU/8000\r\na=rtpmap:100 telephone-event/8000\r\n";
    let (answer, n) = answer_sdp(
        &offer("RTP/AVP", "0 100", maps),
        &local(),
        SrtpPolicy::Optional,
    )
    .unwrap();
    assert_eq!(n.dtmf_pt, Some(100));
    assert!(
        answer.contains("a=rtpmap:100 telephone-event/8000\r\n"),
        "{answer}"
    );
    let (_, none) = answer_sdp(&offer("RTP/AVP", "0", ""), &local(), SrtpPolicy::Optional).unwrap();
    assert_eq!(none.dtmf_pt, None, "no telephone-event offered, none used");
}

#[test]
fn srtp_required_refuses_offer_without_crypto() {
    let result = answer_sdp(&offer("RTP/AVP", "0", ""), &local(), SrtpPolicy::Required);
    assert_eq!(result.err(), Some(SdpError::SrtpRequired));
    assert_eq!(SdpError::SrtpRequired.sip_status(), 488);
}

#[test]
fn an_sdes_offer_gets_an_sdes_answer_with_our_own_key() {
    let (answer, n) = answer_sdp(
        &offer("RTP/SAVP", "0 101", &format!("{MAPS}{CRYPTO}")),
        &local(),
        SrtpPolicy::Optional,
    )
    .unwrap();
    let keys = n.srtp.as_ref().unwrap();
    assert_eq!(
        keys.remote.to_base64(),
        "WVNfX19zZW1jdGwgKCkgewkyMjA7fQp9CnVubGVz"
    );
    assert_ne!(keys.local.to_base64(), keys.remote.to_base64());
    assert!(answer.contains("m=audio 32000 RTP/SAVP 0 101\r\n"));
    assert!(answer.contains(&format!(
        "a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{}\r\n",
        keys.local.to_base64()
    )));
}

#[test]
fn srtp_keys_are_per_call_and_random() {
    let keys: Vec<String> = (0..20)
        .map(|_| {
            let (_, pending) = offer_sdp(&local(), SrtpPolicy::Required).unwrap();
            pending.local_key().unwrap().to_base64()
        })
        .collect();
    let mut unique = keys.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), keys.len());
    assert!(
        keys.iter().all(|k| k.len() == 40),
        "30 bytes of key and salt"
    );
}

#[test]
fn srtp_keys_never_in_debug() {
    let (_, n) = answer_sdp(
        &offer(
            "RTP/SAVP",
            "0",
            &format!("a=rtpmap:0 PCMU/8000\r\n{CRYPTO}"),
        ),
        &local(),
        SrtpPolicy::Optional,
    )
    .unwrap();
    let keys = n.srtp.clone().unwrap();
    for text in [
        format!("{n:?}"),
        format!("{keys:?}"),
        format!("{:?}", keys.local),
    ] {
        assert!(!text.contains(&keys.local.to_base64()), "{text}");
        assert!(!text.contains(&keys.remote.to_base64()), "{text}");
        assert!(!text.contains("WVNf"), "{text}");
    }
}

#[test]
fn offer_answer_round_trip() {
    let (ours, pending) = offer_sdp(&local(), SrtpPolicy::Required).unwrap();
    assert!(ours.contains("RTP/SAVP"));
    let peer = LocalMedia::new("198.51.100.4".parse().unwrap(), 40_000);
    let (answer, theirs) = answer_sdp(&ours, &peer, SrtpPolicy::Required).unwrap();
    assert_eq!(theirs.codec, Codec::Opus);
    let n = accept_answer(pending, &answer).unwrap();
    assert_eq!(n.codec, Codec::Opus);
    assert_eq!(
        n.remote,
        SocketAddr::new("198.51.100.4".parse().unwrap(), 40000)
    );
    let (mine, peers) = (n.srtp.unwrap(), theirs.srtp.unwrap());
    assert_eq!(mine.local.to_base64(), peers.remote.to_base64());
    assert_eq!(mine.remote.to_base64(), peers.local.to_base64());
}

#[test]
fn an_answer_without_crypto_to_a_required_offer_is_refused() {
    let (_, pending) = offer_sdp(&local(), SrtpPolicy::Required).unwrap();
    let answer = offer("RTP/AVP", "0", "a=rtpmap:0 PCMU/8000\r\n");
    assert_eq!(
        accept_answer(pending, &answer).err(),
        Some(SdpError::SrtpRequired)
    );
}

#[test]
fn a_rejected_or_missing_audio_stream_is_an_error() {
    let rejected = offer("RTP/AVP", "0", "").replace("m=audio 40000", "m=audio 0");
    assert_eq!(
        answer_sdp(&rejected, &local(), SrtpPolicy::Optional).err(),
        Some(SdpError::NoAudio)
    );
    assert_eq!(
        answer_sdp(
            "v=0\r\nc=IN IP4 1.2.3.4\r\nm=video 4 RTP/AVP 96\r\n",
            &local(),
            SrtpPolicy::Optional
        )
        .err(),
        Some(SdpError::NoAudio)
    );
}

#[test]
fn media_level_connection_overrides_session_level() {
    let sdp = "v=0\r\nc=IN IP4 198.51.100.4\r\nm=audio 40000 RTP/AVP 0\r\nc=IN IP4 192.0.2.9\r\n";
    let (_, n) = answer_sdp(sdp, &local(), SrtpPolicy::Optional).unwrap();
    assert_eq!(n.remote.ip(), "192.0.2.9".parse::<IpAddr>().unwrap());
}

/// A telephone-event payload type equal to the audio one would make every
/// audio packet a digit: DTMF is dropped from such a negotiation.
#[test]
fn telephone_event_on_the_audio_payload_type_is_dropped() {
    let maps = "a=rtpmap:101 PCMU/8000\r\na=rtpmap:101 telephone-event/8000\r\n";
    let (answer, n) = answer_sdp(
        &offer("RTP/AVP", "101", maps),
        &local(),
        SrtpPolicy::Optional,
    )
    .unwrap();
    assert_eq!(n.dtmf_pt, None);
    assert!(!answer.contains("telephone-event"), "{answer}");
}

/// ★ A crafted offer must not aim the agent's RTP at the host's own
/// services or at addresses no peer can have: loopback, unspecified,
/// multicast, broadcast and link-local addresses, and privileged ports, are
/// refused with 488. Loopback is allowed only when explicitly configured
/// (tests and local development).
#[test]
fn media_targets_that_cannot_be_a_peer_are_refused() {
    let at = |c: &str, port: u16| format!("v=0\r\nc=IN IP4 {c}\r\nm=audio {port} RTP/AVP 0\r\n");
    for (c, port) in [
        ("127.0.0.1", 40000),
        ("0.0.0.0", 40000),
        ("224.0.0.1", 40000),
        ("255.255.255.255", 40000),
        ("169.254.10.10", 40000),
        ("198.51.100.4", 379),
    ] {
        let result = answer_sdp(&at(c, port), &local(), SrtpPolicy::Optional);
        assert_eq!(result.err(), Some(SdpError::BadAddress), "{c}:{port}");
    }
    let v6 = "v=0\r\nc=IN IP6 ::1\r\nm=audio 40000 RTP/AVP 0\r\n";
    assert_eq!(
        answer_sdp(v6, &local(), SrtpPolicy::Optional).err(),
        Some(SdpError::BadAddress)
    );
    assert_eq!(SdpError::BadAddress.sip_status(), 488);

    let mut dev = local();
    dev.allow_loopback = true;
    assert!(answer_sdp(&at("127.0.0.1", 40000), &dev, SrtpPolicy::Optional).is_ok());
    assert!(answer_sdp(&at("198.51.100.4", 40000), &local(), SrtpPolicy::Optional).is_ok());
}

/// SDES keys the agent cannot use are not taken: a session parameter
/// (`UNENCRYPTED_SRTP`, `KDR`, ...), a key that is not exactly 30 bytes, an MKI,
/// or the 32-bit tag suite. A SAVP offer with no usable key is refused, never
/// answered in the clear.
#[test]
fn unusable_sdes_keys_are_refused() {
    let key = "WVNfX19zZW1jdGwgKCkgewkyMjA7fQp9CnVubGVz";
    for crypto in [
        format!("a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{key} UNENCRYPTED_SRTP\r\n"),
        format!("a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{key} KDR=10\r\n"),
        format!("a=crypto:1 AES_CM_128_HMAC_SHA1_32 inline:{key}\r\n"),
        format!("a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{key}|2^20|1:4\r\n"),
        "a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:WVNfX19zZW1jdGwgKCkgewkyMjA7fQp9CnVubGVzc2VzCg==\r\n".to_owned(),
    ] {
        let sdp = offer("RTP/SAVP", "0", &format!("a=rtpmap:0 PCMU/8000\r\n{crypto}"));
        for policy in [SrtpPolicy::Optional, SrtpPolicy::Required] {
            assert_eq!(answer_sdp(&sdp, &local(), policy).err(), Some(SdpError::SrtpRequired), "{crypto}");
        }
    }
    // A lifetime alone is fine.
    let lifetime = offer(
        "RTP/SAVP",
        "0",
        &format!(
            "a=rtpmap:0 PCMU/8000\r\na=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{key}|2^31\r\n"
        ),
    );
    assert!(answer_sdp(&lifetime, &local(), SrtpPolicy::Required).is_ok());
}

/// An answer that echoes our own key back would let our own packets,
/// reflected, authenticate as the peer's.
#[test]
fn an_answer_reflecting_our_key_is_refused() {
    let (ours, pending) = offer_sdp(&local(), SrtpPolicy::Required).unwrap();
    let reflected = ours.replace("203.0.113.7", "198.51.100.4");
    assert_eq!(
        accept_answer(pending, &reflected).err(),
        Some(SdpError::SrtpRequired)
    );
}

/// The media path packetizes 20 ms; a peer that answers another ptime would
/// be cut to 20 ms a packet and distorted. Refused.
#[test]
fn an_answer_with_another_ptime_is_refused() {
    let (_, pending) = offer_sdp(&local(), SrtpPolicy::Optional).unwrap();
    let answer = offer("RTP/AVP", "0", "a=rtpmap:0 PCMU/8000\r\na=ptime:30\r\n");
    assert_eq!(
        accept_answer(pending, &answer).err(),
        Some(SdpError::UnsupportedPtime)
    );
    assert_eq!(SdpError::UnsupportedPtime.sip_status(), 488);
}

proptest! {
    /// Whatever a peer sends as SDP, answering it never panics.
    #[test]
    fn arbitrary_sdp_never_panics(text in "(?s).{0,600}") {
        let _ = answer_sdp(&text, &local(), SrtpPolicy::Optional);
        let _ = answer_sdp(&text, &local(), SrtpPolicy::Required);
    }

    #[test]
    fn mangled_offers_never_panic(
        lines in proptest::collection::vec(
            prop_oneof![
                Just("m=audio 40000 RTP/SAVP 0 8 96 101".to_owned()),
                Just("c=IN IP4 198.51.100.4".to_owned()),
                Just(CRYPTO.trim_end().to_owned()),
                "a=rtpmap:[0-9]{0,4} [a-zA-Z0-9/]{0,20}",
                "a=crypto:[0-9]{0,3} [A-Z_0-9]{0,30} inline:[A-Za-z0-9+/=|:]{0,60}",
                "m=audio [0-9]{0,6} RTP/S?AVP[ 0-9]{0,20}",
                "c=IN IP[46] [0-9a-f.:]{0,40}",
            ],
            0..12,
        )
    ) {
        let text = lines.join("\r\n");
        let _ = answer_sdp(&text, &local(), SrtpPolicy::Optional);
    }
}

/// Preferring SRTP offers a key without demanding it: every kind of peer can answer.
#[test]
fn a_preferred_key_is_used_when_answered_and_dropped_when_not() {
    let (ours, pending) = offer_sdp(&local(), SrtpPolicy::Preferred).unwrap();
    assert!(ours.contains("RTP/AVP ") && ours.contains("a=crypto:1 "));
    for (proto, extra, keyed) in [
        ("RTP/AVP", "", false),
        ("RTP/AVP", CRYPTO, true),
        ("RTP/SAVP", CRYPTO, true),
    ] {
        let n = accept_answer(pending.clone(), &offer(proto, "0", extra)).unwrap();
        assert_eq!(n.srtp.is_some(), keyed, "{proto} {extra}");
    }
    // A SAVP answer without a key is broken, not plain.
    assert!(accept_answer(pending.clone(), &offer("RTP/SAVP", "0", "")).is_err());
    // A peer that copies our key line back has not made one: it does not encrypt.
    let line = ours.lines().find(|l| l.starts_with("a=crypto")).unwrap();
    let n = accept_answer(pending, &offer("RTP/AVP", "0", &format!("{line}\r\n"))).unwrap();
    assert!(n.srtp.is_none());
}

#[test]
fn an_optional_key_in_an_offer_is_taken_only_when_preferred() {
    let theirs = offer("RTP/AVP", "0", CRYPTO);
    let (answer, n) = answer_sdp(&theirs, &local(), SrtpPolicy::Preferred).unwrap();
    assert!(n.srtp.is_some());
    // The offer's profile, with our own key.
    assert!(answer.contains("RTP/AVP ") && answer.contains("a=crypto:1 "));
    let (answer, n) = answer_sdp(&theirs, &local(), SrtpPolicy::Optional).unwrap();
    assert!(n.srtp.is_none() && !answer.contains("a=crypto"));
    let (_, n) = answer_sdp(&offer("RTP/AVP", "0", ""), &local(), SrtpPolicy::Preferred).unwrap();
    assert!(n.srtp.is_none());
}
