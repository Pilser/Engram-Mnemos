//! Pure header helpers for delivering artifact bytes over HTTP.
//!
//! These functions never touch the network or the filesystem: they turn a
//! sha256 and a display name into safe header values. `mnemos-mcp-http` keeps
//! a copy because adding a cross-crate dependency is out of scope for WP-06b.

/// RFC 6266-safe `Content-Disposition` value for `name`.
///
/// CR, LF, and `"` are stripped (header injection). Non-ASCII names get an
/// extra `filename*` with percent-encoded UTF-8; the quoted `filename` stays
/// ASCII. An empty name becomes `"?"`.
#[must_use]
pub fn content_disposition(name: &str, inline: bool) -> String {
    let clean: String = name
        .chars()
        .filter(|ch| !matches!(ch, '\r' | '\n' | '"'))
        .collect();
    let clean = if clean.is_empty() {
        "?".to_string()
    } else {
        clean
    };
    let disposition = if inline { "inline" } else { "attachment" };
    if clean.is_ascii() {
        return format!("{disposition}; filename=\"{clean}\"");
    }
    // Per CHAR, not per byte: a multi-byte UTF-8 char must collapse to one
    // '?' rather than one per byte, or "café" becomes "caf??".
    let ascii: String = clean
        .chars()
        .map(|ch| if ch.is_ascii() { ch } else { '?' })
        .collect();
    let mut encoded = String::with_capacity(clean.len());
    for byte in clean.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push_str(&format!("{byte:02X}"));
        }
    }
    format!(
        "{disposition}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}"
    )
}

/// Strong ETag for a sha256: `"<sha>"`.
#[must_use]
pub fn etag_for(sha256: &str) -> String {
    format!("\"{sha256}\"")
}

/// Whether an `If-None-Match` header matches our ETag.
///
/// Accepts a comma-separated list and the wildcard `*`. A weak prefix is
/// deliberately not accepted: our ETag is strong (byte-for-byte content).
#[must_use]
pub fn etag_matches(if_none_match: Option<&str>, sha256: &str) -> bool {
    let Some(header) = if_none_match else {
        return false;
    };
    let etag = etag_for(sha256);
    header
        .split(',')
        .map(str::trim)
        .any(|candidate| candidate == "*" || candidate == etag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition_strips_injection_characters() {
        assert_eq!(
            content_disposition("a\"b\r\nc.txt", true),
            "inline; filename=\"abc.txt\""
        );
        assert_eq!(
            content_disposition("report.pdf", false),
            "attachment; filename=\"report.pdf\""
        );
    }

    #[test]
    fn content_disposition_percent_encodes_non_ascii() {
        assert_eq!(
            content_disposition("café.txt", true),
            "inline; filename=\"caf?.txt\"; filename*=UTF-8''caf%C3%A9.txt"
        );
    }

    #[test]
    fn content_disposition_empty_name_uses_question_mark() {
        assert_eq!(content_disposition("", true), "inline; filename=\"?\"");
        assert_eq!(
            content_disposition("\r\n\"", false),
            "attachment; filename=\"?\""
        );
    }

    #[test]
    fn etag_helpers_match_exact_list_and_wildcard() {
        let sha = "a".repeat(64);
        assert_eq!(etag_for(&sha), format!("\"{sha}\""));
        assert!(etag_matches(Some(&format!("\"{sha}\"")), &sha));
        assert!(etag_matches(Some(&format!("\"other\", \"{sha}\"")), &sha));
        assert!(etag_matches(Some("*"), &sha));
        assert!(!etag_matches(Some("\"other\""), &sha));
        assert!(!etag_matches(None, &sha));
    }
}
