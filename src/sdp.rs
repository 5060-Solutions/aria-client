//! Minimal RFC 3264 SDP helpers for hold, resume, and direction tracking.

/// Rewrites an SDP offer with a new `m=audio` direction (`sendonly`, `sendrecv`,
/// `recvonly`, `inactive`) and increments the `o=` session version by 1.
#[must_use]
pub(crate) fn sdp_with_direction(sdp: &str, direction: &str) -> String {
    let mut out = String::with_capacity(sdp.len() + 16);
    let mut saw_dir = false;
    for line in sdp.lines().map(|l| l.trim_end_matches('\r')) {
        if let Some(rest) = line.strip_prefix("o=") {
            out.push_str("o=");
            out.push_str(&bump_origin_version(rest));
            out.push_str("\r\n");
            continue;
        }
        if matches!(
            line,
            "a=sendrecv" | "a=sendonly" | "a=recvonly" | "a=inactive"
        ) {
            out.push_str("a=");
            out.push_str(direction);
            out.push_str("\r\n");
            saw_dir = true;
            continue;
        }
        if !line.is_empty() {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    if !saw_dir {
        out.push_str("a=");
        out.push_str(direction);
        out.push_str("\r\n");
    }
    out
}

/// Returns the stream direction attribute of an incoming SDP (`sendrecv` if omitted).
#[must_use]
pub(crate) fn sdp_direction(sdp: &str) -> &'static str {
    for line in sdp.lines().map(|l| l.trim_end_matches('\r')) {
        match line {
            "a=sendonly" => return "sendonly",
            "a=recvonly" => return "recvonly",
            "a=inactive" => return "inactive",
            "a=sendrecv" => return "sendrecv",
            _ => {}
        }
    }
    "sendrecv"
}

/// Picks the RFC 3264 answer direction for a peer offer direction.
#[must_use]
pub(crate) fn answer_direction_for(remote_dir: &str) -> &'static str {
    match remote_dir {
        "sendonly" => "recvonly",
        "recvonly" => "sendonly",
        "inactive" => "inactive",
        _ => "sendrecv",
    }
}

/// Bumps the session-version field (token index 2) in an `o=` value.
fn bump_origin_version(origin_rest: &str) -> String {
    let mut parts: Vec<String> = origin_rest
        .split_whitespace()
        .map(ToOwned::to_owned)
        .collect();
    if let Some(ver) = parts.get_mut(2) {
        let next = ver.parse::<u64>().unwrap_or(1).saturating_add(1);
        *ver = next.to_string();
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::{answer_direction_for, sdp_direction, sdp_with_direction};

    #[test]
    fn hold_sdp_bumps_version_and_sets_sendonly() {
        let base = "v=0\r\no=- 10 2 IN IP4 127.0.0.1\r\ns=-\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio 40000 RTP/AVP 0\r\na=sendrecv\r\n";
        let held = sdp_with_direction(base, "sendonly");
        assert!(held.contains("o=- 10 3 IN IP4 127.0.0.1\r\n"));
        assert!(held.contains("a=sendonly\r\n"));
        assert!(!held.contains("a=sendrecv"));
        assert_eq!(sdp_direction(&held), "sendonly");
        assert_eq!(answer_direction_for("sendonly"), "recvonly");
    }
}
