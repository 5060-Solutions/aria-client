//! The wire parser: strict, bounded and panic-free. It checks the limits while it
//! reads (header count, line length), unfolds continuation lines, expands compact
//! header names, and refuses a message missing a header every transaction needs.
//!
//! Typed SIP parsing elsewhere in the 5060 crates (`sip-5060`, through
//! `aria-sip-stack`'s parser) builds a full message model; the agent needs a few
//! headers and arbitrary extension headers (`X-Aria-*`, `Refer-To`, `Event`), so it
//! keeps the raw header list and reads what it needs.

use crate::Limits;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Start {
    Request { method: String, uri: String },
    Response { code: u16, reason: String },
}

#[derive(Debug, Clone)]
pub(crate) struct Message {
    pub start: Start,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParseError {
    TooManyHeaders,
    LineTooLong,
    Malformed(&'static str),
}

const COMPACT: [(&str, &str); 15] = [
    ("i", "Call-ID"),
    ("m", "Contact"),
    ("e", "Content-Encoding"),
    ("l", "Content-Length"),
    ("c", "Content-Type"),
    ("f", "From"),
    ("s", "Subject"),
    ("k", "Supported"),
    ("t", "To"),
    ("v", "Via"),
    ("r", "Refer-To"),
    ("b", "Referred-By"),
    ("o", "Event"),
    ("x", "Session-Expires"),
    ("u", "Allow-Events"),
];

fn expand(name: &str) -> String {
    if name.len() == 1 {
        for (short, long) in COMPACT {
            if name.eq_ignore_ascii_case(short) {
                return long.to_owned();
            }
        }
    }
    name.to_owned()
}

fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.!%*_+`'~".contains(&b))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Parses one message. The caller has already checked the total size.
pub(crate) fn parse(bytes: &[u8], limits: &Limits) -> Result<Message, ParseError> {
    let (head, rest) = match find(bytes, b"\r\n\r\n") {
        Some(i) => (&bytes[..i], &bytes[i + 4..]),
        None => match find(bytes, b"\n\n") {
            Some(i) => (&bytes[..i], &bytes[i + 2..]),
            None => return Err(ParseError::Malformed("no end of headers")),
        },
    };
    let head = std::str::from_utf8(head).map_err(|_| ParseError::Malformed("not UTF-8"))?;
    let mut lines = head.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let first = lines.next().unwrap_or_default();
    if first.len() > limits.max_line {
        return Err(ParseError::LineTooLong);
    }
    let start = parse_start(first)?;

    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.starts_with([' ', '\t']) {
            let Some(last) = headers.last_mut() else {
                return Err(ParseError::Malformed("continuation first"));
            };
            if line.chars().any(|c| c.is_control() && c != '\t') {
                return Err(ParseError::Malformed("control character in a folded line"));
            }
            last.1.push(' ');
            last.1.push_str(line.trim());
            if last.1.len() > limits.max_line {
                return Err(ParseError::LineTooLong);
            }
            continue;
        }
        if line.len() > limits.max_line {
            return Err(ParseError::LineTooLong);
        }
        if headers.len() >= limits.max_headers {
            return Err(ParseError::TooManyHeaders);
        }
        let (name, value) = line
            .split_once(':')
            .ok_or(ParseError::Malformed("header without colon"))?;
        let name = name.trim();
        if !is_token(name) {
            return Err(ParseError::Malformed("bad header name"));
        }
        let value = value.trim();
        if value.chars().any(|c| c.is_control() && c != '\t') {
            return Err(ParseError::Malformed("control character in header"));
        }
        headers.push((expand(name), value.to_owned()));
    }

    let mut msg = Message {
        start,
        headers,
        body: Vec::new(),
    };
    if msg.headers_named("Content-Length").count() > 1 {
        return Err(ParseError::Malformed("two Content-Length headers"));
    }
    let body = match msg.header("Content-Length") {
        Some(v) => {
            if v.is_empty() || v.len() > 9 || !v.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ParseError::Malformed("bad Content-Length"));
            }
            let n: usize = v
                .parse()
                .map_err(|_| ParseError::Malformed("bad Content-Length"))?;
            rest.get(..n)
                .ok_or(ParseError::Malformed("body shorter than Content-Length"))?
        }
        None => rest,
    };
    msg.body = body.to_vec();
    msg.validate()?;
    Ok(msg)
}

fn parse_start(line: &str) -> Result<Start, ParseError> {
    if let Some(rest) = line.strip_prefix("SIP/2.0 ") {
        let (code, reason) = rest.split_once(' ').unwrap_or((rest, ""));
        if code.len() != 3 {
            return Err(ParseError::Malformed("bad status code"));
        }
        let code: u16 = code
            .parse()
            .map_err(|_| ParseError::Malformed("bad status code"))?;
        if !(100..=699).contains(&code) {
            return Err(ParseError::Malformed("status out of range"));
        }
        return Ok(Start::Response {
            code,
            reason: reason.to_owned(),
        });
    }
    let mut parts = line.split(' ');
    let (Some(method), Some(uri), Some("SIP/2.0"), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ParseError::Malformed("bad request line"));
    };
    if method.is_empty() || method.len() > 32 || !method.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(ParseError::Malformed("bad method"));
    }
    if uri.is_empty() || !uri.contains(':') {
        return Err(ParseError::Malformed("bad request URI"));
    }
    Ok(Start::Request {
        method: method.to_owned(),
        uri: uri.to_owned(),
    })
}

/// A parsed `Via` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Via {
    pub transport: String,
    pub sent_by: String,
    pub branch: String,
}

/// A parsed name-addr or addr-spec (`From`, `To`, `Contact` ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NameAddr {
    pub display: Option<String>,
    pub uri: String,
    pub params: Vec<(String, Option<String>)>,
}

impl NameAddr {
    pub(crate) fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .and_then(|(_, v)| v.as_deref())
    }

    pub(crate) fn tag(&self) -> Option<&str> {
        self.param("tag")
    }
}

/// Splits a header value on commas outside quotes and angle brackets.
pub(crate) fn split_commas(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut quoted, mut angle, mut escaped) = (false, false, false);
    let mut start = 0;
    for (i, c) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            ',' if !quoted && !angle => {
                let part = value.get(start..i).unwrap_or_default().trim();
                if !part.is_empty() {
                    out.push(part);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let part = value.get(start..).unwrap_or_default().trim();
    if !part.is_empty() {
        out.push(part);
    }
    out
}

fn parse_params(s: &str) -> Vec<(String, Option<String>)> {
    s.split(';')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((n, v)) => (
                n.trim().to_owned(),
                Some(v.trim().trim_matches('"').to_owned()),
            ),
            None => (p.to_owned(), None),
        })
        .collect()
}

pub(crate) fn name_addr(value: &str) -> Option<NameAddr> {
    let value = value.trim();
    if let Some(lt) = value.find('<') {
        let gt = value.get(lt..)?.find('>')? + lt;
        let display = value.get(..lt)?.trim().trim_matches('"').trim();
        let uri = value.get(lt + 1..gt)?.trim();
        if uri.is_empty() {
            return None;
        }
        Some(NameAddr {
            display: (!display.is_empty()).then(|| display.to_owned()),
            uri: uri.to_owned(),
            params: parse_params(value.get(gt + 1..)?),
        })
    } else {
        let (uri, params) = value.split_once(';').unwrap_or((value, ""));
        if uri.is_empty() || !uri.contains(':') {
            return None;
        }
        Some(NameAddr {
            display: None,
            uri: uri.to_owned(),
            params: parse_params(params),
        })
    }
}

pub(crate) fn via(value: &str) -> Option<Via> {
    let (proto, rest) = value.trim().split_once(char::is_whitespace)?;
    let mut proto = proto.split('/');
    let (Some(name), Some(version), Some(transport), None) =
        (proto.next(), proto.next(), proto.next(), proto.next())
    else {
        return None;
    };
    if !name.eq_ignore_ascii_case("SIP") || version != "2.0" || !is_token(transport) {
        return None;
    }
    let (sent_by, params) = rest.trim().split_once(';').unwrap_or((rest.trim(), ""));
    let sent_by = sent_by.trim();
    if sent_by.is_empty() || sent_by.contains(char::is_whitespace) {
        return None;
    }
    let branch = parse_params(params)
        .into_iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("branch"))
        .and_then(|(_, v)| v)
        .unwrap_or_default();
    Some(Via {
        transport: transport.to_ascii_uppercase(),
        sent_by: sent_by.to_owned(),
        branch,
    })
}

impl Message {
    fn validate(&self) -> Result<(), ParseError> {
        for required in ["Via", "From", "To", "Call-ID", "CSeq"] {
            if self.header(required).is_none_or(str::is_empty) {
                return Err(ParseError::Malformed("missing a required header"));
            }
        }
        let (_, cseq_method) = self.cseq().ok_or(ParseError::Malformed("bad CSeq"))?;
        if let Start::Request { method, .. } = &self.start
            && *method != cseq_method
        {
            return Err(ParseError::Malformed("CSeq method differs"));
        }
        self.top_via().ok_or(ParseError::Malformed("bad Via"))?;
        self.from().ok_or(ParseError::Malformed("bad From"))?;
        self.to().ok_or(ParseError::Malformed("bad To"))?;
        if self
            .call_id()
            .is_none_or(|c| c.len() > 256 || c.contains(char::is_whitespace))
        {
            return Err(ParseError::Malformed("bad Call-ID"));
        }
        Ok(())
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn headers_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.headers
            .iter()
            .filter(move |(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Every comma-separated value of every header `name`, in order.
    pub(crate) fn values<'a>(&'a self, name: &'a str) -> Vec<&'a str> {
        self.headers_named(name).flat_map(split_commas).collect()
    }

    pub(crate) fn method(&self) -> Option<&str> {
        match &self.start {
            Start::Request { method, .. } => Some(method),
            Start::Response { .. } => None,
        }
    }

    pub(crate) fn request_uri(&self) -> Option<&str> {
        match &self.start {
            Start::Request { uri, .. } => Some(uri),
            Start::Response { .. } => None,
        }
    }

    pub(crate) fn code(&self) -> Option<u16> {
        match &self.start {
            Start::Response { code, .. } => Some(*code),
            Start::Request { .. } => None,
        }
    }

    pub(crate) fn call_id(&self) -> Option<&str> {
        self.header("Call-ID")
    }

    pub(crate) fn cseq(&self) -> Option<(u32, String)> {
        let v = self.header("CSeq")?;
        let (n, m) = v.split_once(char::is_whitespace)?;
        let n: u32 = n.trim().parse().ok()?;
        let m = m.trim();
        if n > 0x7fff_ffff || !m.bytes().all(|b| b.is_ascii_uppercase()) || m.is_empty() {
            return None;
        }
        Some((n, m.to_owned()))
    }

    pub(crate) fn top_via(&self) -> Option<Via> {
        via(split_commas(self.header("Via")?).first()?)
    }

    pub(crate) fn from(&self) -> Option<NameAddr> {
        name_addr(self.header("From")?)
    }

    pub(crate) fn to(&self) -> Option<NameAddr> {
        name_addr(self.header("To")?)
    }

    pub(crate) fn contact(&self) -> Option<NameAddr> {
        name_addr(split_commas(self.header("Contact")?).first()?)
    }

    pub(crate) fn content_type(&self) -> Option<String> {
        self.header("Content-Type").map(|v| {
            v.split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        })
    }

    pub(crate) fn body_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.body).ok()
    }

    /// Whether a comma-separated option header (Supported, Require, Allow) lists
    /// `option`.
    pub(crate) fn lists(&self, header: &str, option: &str) -> bool {
        self.headers_named(header)
            .flat_map(|v| v.split(','))
            .any(|o| o.trim().eq_ignore_ascii_case(option))
    }
}
