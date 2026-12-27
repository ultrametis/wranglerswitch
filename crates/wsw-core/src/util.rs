//! Small shared helpers: timestamps, name validation, log scraping.

use chrono::{DateTime, Local, NaiveDateTime, SecondsFormat, TimeZone, Utc};

/// Current UTC time as ISO-8601 with milliseconds, like JS `toISOString()`.
pub fn iso_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn iso_from_ms(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_else(iso_now)
}

/// Parse the timestamp formats wrangler writes / APIs return into epoch ms.
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.timestamp_millis());
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            if let Some(local) = Local.from_local_datetime(&naive).single() {
                return Some(local.timestamp_millis());
            }
        }
    }
    None
}

/// JS `Math.round`: halves round towards +infinity (round(-0.5) == -0).
pub fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

/// Approximates `new Date(ms).toLocaleString()` in a zh-CN locale.
pub fn local_datetime(ms: i64) -> String {
    match Utc.timestamp_millis_opt(ms).single() {
        Some(d) => d
            .with_timezone(&Local)
            .format("%Y/%-m/%-d %H:%M:%S")
            .to_string(),
        None => String::from("Invalid Date"),
    }
}

/// Same formatting, taking an ISO string (returns the input when unparseable).
pub fn local_from_iso(iso: &str) -> String {
    match parse_iso_ms(iso) {
        Some(ms) => local_datetime(ms),
        None => iso.to_string(),
    }
}

/// Profile names double as file names; allow e-mail characters so accounts
/// can be saved under their own address.
pub fn validate_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let first_ok = matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric());
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@' | '+'));
    if !first_ok || !rest_ok || name.chars().count() > 100 {
        return Err(format!(
            "invalid profile name {} — use letters, digits, \".\", \"_\", \"-\", \"@\" or \"+\"",
            serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\""))
        ));
    }
    Ok(())
}

/// Remove ANSI CSI escape sequences (colour codes wrangler emits).
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            // parameter bytes 0-9 ; ? then final byte A-Za-z
            while let Some(&n) = chars.peek() {
                if n.is_ascii_digit() || n == ';' || n == '?' {
                    chars.next();
                } else {
                    if n.is_ascii_alphabetic() {
                        chars.next();
                    }
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn is_email_local(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-')
}

fn is_email_domain(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-')
}

/// First `local@domain.tld` e-mail address in a blob of text.
pub fn find_email(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if !is_email_local(chars[i]) || (i > 0 && is_email_local(chars[i - 1])) {
            i += 1;
            continue;
        }
        let local_start = i;
        while i < chars.len() && is_email_local(chars[i]) {
            i += 1;
        }
        if i >= chars.len() || chars[i] != '@' {
            continue;
        }
        let at = i;
        i += 1;
        let dom_start = i;
        while i < chars.len() && is_email_domain(chars[i]) {
            i += 1;
        }
        if i == dom_start {
            continue;
        }
        // domain must end with ".<alpha>{2,}" — find the last dot in the run
        let dom_end = i;
        let mut dot = None;
        for j in (dom_start..dom_end).rev() {
            if chars[j] == '.' {
                dot = Some(j);
                break;
            }
        }
        if let Some(d) = dot {
            if d > dom_start && dom_end - d - 1 >= 2 && chars[d + 1..dom_end].iter().all(|c| c.is_ascii_alphabetic()) {
                let s: String = chars[local_start..dom_end].iter().collect();
                return Some(s);
            }
        }
        // Not a valid address; continue scanning after the '@' to avoid
        // re-matching the same local part.
        let _ = at;
    }
    None
}

/// Best-effort e-mail extraction from `wrangler whoami` output.
pub fn parse_whoami_email(raw: &str) -> Option<String> {
    let text = strip_ansi(raw);
    let lower = text.to_ascii_lowercase();
    let needle = "associated with the email";
    if let Some(pos) = lower.find(needle) {
        let mut rest = &text[pos + needle.len()..];
        rest = rest.trim_start_matches(char::is_whitespace);
        if let Some(stripped) = rest.strip_prefix(['`', '\'', '"']) {
            rest = stripped;
        }
        let token: String = rest
            .chars()
            .take_while(|c| !c.is_whitespace() && !matches!(c, '`' | '\'' | '"'))
            .collect();
        if let Some(at) = token.find('@') {
            if at > 0 && at + 1 < token.len() {
                let clean = token.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
                if clean.len() > at {
                    return Some(clean.to_string());
                }
            }
        }
    }
    find_email(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_rules() {
        assert!(validate_name("me@example.com").is_ok());
        assert!(validate_name("account-2").is_ok());
        assert!(validate_name("a+b@c.io").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name("-bad").is_err());
        assert!(validate_name("has space").is_err());
        assert!(validate_name(&"a".repeat(101)).is_err());
    }

    #[test]
    fn emails_from_logs() {
        assert_eq!(
            parse_whoami_email("You are logged in with an OAuth Token, associated with the email `me@example.com`."),
            Some("me@example.com".into())
        );
        assert_eq!(
            parse_whoami_email("\x1b[36mAccount\x1b[0m: other@corp.co.uk, ok"),
            Some("other@corp.co.uk".into())
        );
        assert_eq!(parse_whoami_email("no address here"), None);
    }

    #[test]
    fn iso_roundtrip() {
        let ms = parse_iso_ms("2026-01-01T00:00:00.000Z").unwrap();
        assert_eq!(iso_from_ms(ms), "2026-01-01T00:00:00.000Z");
        assert_eq!(js_round(2.5), 3);
        assert_eq!(js_round(-0.2), 0);
    }
}
