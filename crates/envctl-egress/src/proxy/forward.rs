//! Rewriting a proxy request into the request the origin should see.

/// Headers that are hop-by-hop and never forwarded.
const DROPPED: [&str; 4] = [
    "proxy-authorization",
    "proxy-connection",
    "keep-alive",
    "connection",
];

/// Headers that frame the request. If `Connection` listed one of these and
/// the proxy dropped it, the origin and the proxy would disagree about where
/// the request ends, so such a request is refused.
const FRAMING: [&str; 3] = ["host", "content-length", "transfer-encoding"];

/// The tokens listed by all `Connection` headers, as written.
pub(super) fn connection_tokens<'a>(values: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    values
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect()
}

/// The first listed token that names a framing header, as written.
pub(super) fn framing_token<'a>(tokens: &[&'a str]) -> Option<&'a str> {
    tokens
        .iter()
        .find(|t| FRAMING.iter().any(|f| t.eq_ignore_ascii_case(f)))
        .copied()
}

/// Build the head to send upstream. `lines` are the raw header lines, in
/// order, paired with their names; kept lines are copied byte for byte.
pub(super) fn rewrite_head<'a>(
    method: &str,
    origin: &str,
    minor: u8,
    headers: impl Iterator<Item = (&'a str, &'a [u8])>,
    listed: &[&str],
) -> Vec<u8> {
    let mut out = format!("{method} {origin} HTTP/1.{minor}\r\n").into_bytes();
    for (name, line) in headers {
        let dropped = DROPPED.iter().any(|d| name.eq_ignore_ascii_case(d))
            || listed.iter().any(|t| name.eq_ignore_ascii_case(t));
        if !dropped {
            out.extend_from_slice(line);
            out.extend_from_slice(b"\r\n");
        }
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    out
}
