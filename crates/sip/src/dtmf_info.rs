//! DTMF over SIP INFO: `application/dtmf-relay` (`Signal=5`, the Cisco format every
//! PBX speaks) and `application/dtmf` (the bare digit). RFC 4733 in RTP is the media
//! crate's.

/// What an INFO body means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InfoDtmf {
    Digit(char),
    /// A DTMF content type with a body that is not one digit.
    Bad,
    /// Not a DTMF content type.
    Unsupported,
}

pub(crate) fn normalize(c: char) -> Option<char> {
    let c = c.to_ascii_uppercase();
    (c.is_ascii_digit() || matches!(c, '*' | '#' | 'A'..='D')).then_some(c)
}

fn digit(value: &str) -> Option<char> {
    match value.trim() {
        "10" => Some('*'),
        "11" => Some('#'),
        v => {
            let mut chars = v.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            normalize(c)
        }
    }
}

pub(crate) fn parse(content_type: Option<&str>, body: &str) -> InfoDtmf {
    match content_type {
        Some("application/dtmf-relay") => body
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once('=')?;
                k.trim().eq_ignore_ascii_case("signal").then_some(v)
            })
            .and_then(digit)
            .map_or(InfoDtmf::Bad, InfoDtmf::Digit),
        Some("application/dtmf") => digit(body).map_or(InfoDtmf::Bad, InfoDtmf::Digit),
        _ => InfoDtmf::Unsupported,
    }
}

pub(crate) fn body(digit: char) -> String {
    format!("Signal={digit}\r\nDuration=160\r\n")
}
