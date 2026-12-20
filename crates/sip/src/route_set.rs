//! Clean-room RFC 3261 §12.1–§12.2 dialog route-set and in-dialog request addressing.

/// Endpoint role when building a dialog route set from `Record-Route` headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// UAC: reverses the `Record-Route` header list received in the response (§12.1.2).
    Uac,
    /// UAS: preserves the `Record-Route` header list received in the INVITE (§12.1.1).
    Uas,
}

/// Request-URI and `Route` headers computed for an in-dialog request (§12.2.1.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogAddressing {
    /// Target URI for the request start line.
    pub request_uri: String,
    /// Ordered `Route` header values to attach to the outgoing request.
    pub routes: Vec<String>,
}

/// Parse one or more `Record-Route` header values into a dialog route set.
///
/// Comma-separated entries on a single header line are split outside `<...>` and `"..."`.
#[must_use]
pub fn from_record_route(headers: &[String], role: Role) -> Vec<String> {
    let mut entries = Vec::new();
    for hdr in headers {
        split_route_list(hdr, &mut entries);
    }
    if role == Role::Uac {
        entries.reverse();
    }
    entries
}

/// Compute the Request-URI and `Route` headers for an in-dialog request (§12.2.1.1).
#[must_use]
pub fn address_in_dialog(route_set: &[String], remote_target: &str) -> DialogAddressing {
    let Some(first) = route_set.first() else {
        return DialogAddressing {
            request_uri: remote_target.to_owned(),
            routes: Vec::new(),
        };
    };

    let first_uri = extract_uri(first);
    if has_loose_route_param(first_uri) {
        DialogAddressing {
            request_uri: remote_target.to_owned(),
            routes: route_set.to_vec(),
        }
    } else {
        let mut routes: Vec<String> = route_set[1..].to_vec();
        routes.push(format!("<{remote_target}>"));
        DialogAddressing {
            request_uri: first_uri.to_owned(),
            routes,
        }
    }
}

fn split_route_list(line: &str, out: &mut Vec<String>) {
    let mut in_quotes = false;
    let mut in_angles = false;
    let mut escaped = false;
    let mut start = 0;

    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '<' if !in_quotes => in_angles = true,
            '>' if !in_quotes => in_angles = false,
            ',' if !in_quotes && !in_angles => {
                let item = line[start..idx].trim();
                if !item.is_empty() {
                    out.push(item.to_owned());
                }
                start = idx + 1;
            }
            _ => {}
        }
    }

    let tail = line[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_owned());
    }
}

fn extract_uri(entry: &str) -> &str {
    let trimmed = entry.trim();
    if let Some(open) = trimmed.find('<')
        && let Some(rel_close) = trimmed[open + 1..].find('>')
    {
        return trimmed[open + 1..open + 1 + rel_close].trim();
    }
    trimmed.split(';').next().map_or(trimmed, str::trim)
}

fn has_loose_route_param(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    let params = lower.split_once(';').map_or("", |(_, p)| p);
    params.split(';').any(|p| {
        let key = p.split('=').next().map_or("", str::trim);
        key == "lr"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uac_reverses_and_splits_record_route_entries() {
        let headers = vec![
            "<sip:p1.example.com;lr>, <sip:p2.example.com;lr>".to_owned(),
            "<sip:p3.example.com;transport=tls;lr>".to_owned(),
        ];
        assert_eq!(
            from_record_route(&headers, Role::Uac),
            vec![
                "<sip:p3.example.com;transport=tls;lr>",
                "<sip:p2.example.com;lr>",
                "<sip:p1.example.com;lr>",
            ]
        );
        assert_eq!(
            from_record_route(&headers, Role::Uas),
            vec![
                "<sip:p1.example.com;lr>",
                "<sip:p2.example.com;lr>",
                "<sip:p3.example.com;transport=tls;lr>",
            ]
        );
    }

    #[test]
    fn loose_and_strict_routing_follow_rfc_3261() {
        let loose = vec!["<sip:proxy.example.com;lr>".to_owned()];
        assert_eq!(
            address_in_dialog(&loose, "sip:bob@192.0.2.2:5060"),
            DialogAddressing {
                request_uri: "sip:bob@192.0.2.2:5060".to_owned(),
                routes: loose,
            }
        );

        let strict = vec![
            "<sip:strict1.example.com>".to_owned(),
            "<sip:strict2.example.com;lr>".to_owned(),
        ];
        assert_eq!(
            address_in_dialog(&strict, "sip:bob@192.0.2.2:5060"),
            DialogAddressing {
                request_uri: "sip:strict1.example.com".to_owned(),
                routes: vec![
                    "<sip:strict2.example.com;lr>".to_owned(),
                    "<sip:bob@192.0.2.2:5060>".to_owned(),
                ],
            }
        );

        assert_eq!(
            address_in_dialog(&[], "sip:bob@192.0.2.2:5060"),
            DialogAddressing {
                request_uri: "sip:bob@192.0.2.2:5060".to_owned(),
                routes: Vec::new(),
            }
        );
    }
}
