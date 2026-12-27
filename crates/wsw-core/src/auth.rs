//! Light-weight TOML field extraction / replacement for wrangler's
//! `default.toml`. Profile files are always copied verbatim; only the refresh
//! path rewrites individual fields, and it keeps every other byte intact.

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Auth {
    pub oauth_token: Option<String>,
    pub refresh_token: Option<String>,
    pub expiration_time: Option<String>,
    pub scopes: usize,
}

/// Locate a top-level `key ... =` line. Returns `(line_start, line_end, line)`
/// where `line` excludes `\r\n` and starts exactly with `key` (the TOML regex
/// used to be anchored at column 0 and allowed spaces before `=`).
fn find_field_line<'a>(text: &'a str, key: &str) -> Option<(usize, usize, &'a str)> {
    let bytes = text.as_bytes();
    let mut start = 0usize;
    loop {
        let end = text[start..]
            .find('\n')
            .map(|i| start + i)
            .unwrap_or(text.len());
        let mut line_end = end;
        if line_end > start && bytes[line_end - 1] == b'\r' {
            line_end -= 1;
        }
        let line = &text[start..line_end];
        if let Some(rest) = line.strip_prefix(key) {
            if rest.trim_start_matches(char::is_whitespace).starts_with('=') {
                return Some((start, line_end, line));
            }
        }
        if end >= text.len() {
            return None;
        }
        start = end + 1;
    }
}

/// Text after `key ... = ...`, with leading whitespace trimmed.
fn after_eq<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(key)?;
    let rest = rest.trim_start_matches(char::is_whitespace);
    let rest = rest.strip_prefix('=')?;
    Some(rest.trim_start_matches(char::is_whitespace))
}

fn quoted_value(line: &str, key: &str) -> Option<String> {
    let v = after_eq(line, key)?;
    let v = v.strip_prefix('"')?;
    let close = v.find('"')?;
    Some(v[..close].to_string())
}

fn bracket_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let v = after_eq(line, key)?;
    let v = v.strip_prefix('[')?;
    let close = v.find(']')?;
    Some(&v[..close])
}

pub fn parse_auth(text: Option<&str>) -> Option<Auth> {
    let text = text?;
    let grab = |key: &str| {
        find_field_line(text, key).and_then(|(_, _, line)| quoted_value(line, key))
    };
    let scopes = find_field_line(text, "scopes")
        .and_then(|(_, _, line)| bracket_value(line, "scopes"))
        .map(|inner| {
            inner
                .split(',')
                .filter(|s| !s.trim().is_empty())
                .count()
        })
        .unwrap_or(0);
    Some(Auth {
        oauth_token: grab("oauth_token"),
        refresh_token: grab("refresh_token"),
        expiration_time: grab("expiration_time"),
        scopes,
    })
}

/// True when the file has a `key = ...` line at all (even with an
/// unquoted / non-bracket value — that is what the refresh validation wants).
pub fn has_field(text: &str, key: &str) -> bool {
    find_field_line(text, key).is_some()
}

/// Replace `key = "..."` / `key = [...]` on its own line with `key = value`,
/// keeping the rest of the file byte-for-byte. Returns `None` when there is
/// no matching line (or its value is neither quoted nor bracketed).
pub fn replace_field(text: &str, key: &str, value: &str) -> Option<String> {
    let (line_start, _line_end, line) = find_field_line(text, key)?;
    let rest = line.strip_prefix(key)?;
    let ws = rest.len() - rest.trim_start_matches(char::is_whitespace).len();
    let eq_pos = key.len() + ws;
    if !line[eq_pos..].starts_with('=') {
        return None;
    }
    let after_eq_start = eq_pos + 1;
    let ws2 = line[after_eq_start..].len()
        - line[after_eq_start..]
            .trim_start_matches(char::is_whitespace)
            .len();
    let value_start = after_eq_start + ws2;
    let tail = &line[value_start..];
    let match_len = if let Some(inner) = tail.strip_prefix('"') {
        inner.find('"')? + 2
    } else if let Some(inner) = tail.strip_prefix('[') {
        inner.find(']')? + 2
    } else {
        return None;
    };
    let match_end = line_start + value_start + match_len;
    let mut out = String::with_capacity(text.len() + value.len());
    out.push_str(&text[..line_start]);
    out.push_str(key);
    out.push_str(" = ");
    out.push_str(value);
    out.push_str(&text[match_end..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "oauth_token = \"access\"\nrefresh_token = \"refresh\"\nexpiration_time = \"2026-01-01T00:00:00.000Z\"\nscopes = [ \"account:read\", \"user:read\" ]\n";

    #[test]
    fn parses_fields() {
        let a = parse_auth(Some(SAMPLE)).unwrap();
        assert_eq!(a.oauth_token.as_deref(), Some("access"));
        assert_eq!(a.refresh_token.as_deref(), Some("refresh"));
        assert_eq!(a.expiration_time.as_deref(), Some("2026-01-01T00:00:00.000Z"));
        assert_eq!(a.scopes, 2);
    }

    #[test]
    fn replaces_only_the_value() {
        let out = replace_field(SAMPLE, "refresh_token", "\"NEW\"").unwrap();
        assert!(out.contains("refresh_token = \"NEW\"\n"));
        assert!(out.contains("oauth_token = \"access\"\n"));
        assert!(out.ends_with("scopes = [ \"account:read\", \"user:read\" ]\n"));
        let scoped = replace_field(&out, "scopes", "[ \"a\" ]").unwrap();
        assert!(scoped.contains("scopes = [ \"a\" ]\n"));
    }

    #[test]
    fn missing_field_returns_none() {
        assert!(replace_field("oauth_token = \"a\"\n", "refresh_token", "\"b\"").is_none());
        assert!(!has_field("oauth_token = \"a\"\n", "refresh_token"));
        assert!(has_field("oauth_token=\"a\"\n", "oauth_token"));
    }

    #[test]
    fn handles_crlf_and_keeps_unrelated_lines() {
        let text = "oauth_token = \"a\"\r\n# comment\r\nrefresh_token = \"b\"\r\nexpiration_time = \"t\"\r\n";
        let out = replace_field(text, "refresh_token", "\"c\"").unwrap();
        assert_eq!(out, "oauth_token = \"a\"\r\n# comment\r\nrefresh_token = \"c\"\r\nexpiration_time = \"t\"\r\n");
    }
}
