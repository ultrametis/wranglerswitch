//! OAuth token refresh — keeps stored profiles from going stale.
//!
//! wrangler stores a short-lived access token plus a refresh token per login
//! and only refreshes the *active* one, on demand. We replicate wrangler's
//! own refresh call (public client id, no secret) so every profile can be
//! renewed in place without spawning wrangler and without touching the
//! current login (except the active profile, which is updated in both places).

use crate::auth::{has_field, parse_auth, replace_field};
use crate::paths::Paths;
use crate::store::{read_active, read_text, sync_back_active_profile};
use crate::util::{iso_from_ms, js_round, local_from_iso};
use chrono::Utc;
use serde_json::Value;
use std::fs;
use std::time::Duration;

const DEFAULT_TOKEN_URL: &str = "https://dash.cloudflare.com/oauth2/token";
const DEFAULT_CLIENT_ID: &str = "54d11594-84e4-41aa-b438-e81b8fa78ee7";

#[derive(Debug, Clone, PartialEq)]
pub enum RefreshErr {
    /// Credentials themselves are unusable — only a fresh login repairs this.
    Unusable(String),
    /// Transient failure (network / server); retrying later may work.
    Other(String),
}

impl RefreshErr {
    pub fn message(&self) -> &str {
        match self {
            RefreshErr::Unusable(m) | RefreshErr::Other(m) => m,
        }
    }
    pub fn is_unusable(&self) -> bool {
        matches!(self, RefreshErr::Unusable(_))
    }
}

#[derive(Debug, Clone)]
pub struct Refreshed {
    pub expires_at: String,
    pub rotated_refresh_token: bool,
}

fn token_url() -> String {
    std::env::var("WRANGLER_TOKEN_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_TOKEN_URL.to_string())
}

fn client_id() -> String {
    std::env::var("WRANGLER_CLIENT_ID")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string())
}

fn number_or(v: Option<&Value>, default: f64) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|f| *f != 0.0 && f.is_finite()).unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok().filter(|f| *f != 0.0 && f.is_finite()).unwrap_or(default),
        Some(Value::Bool(true)) => 1.0,
        _ => default,
    }
}

pub fn refresh_profile(paths: &Paths, name: &str) -> Result<Refreshed, RefreshErr> {
    // If this profile is active, wrangler may have rotated its tokens since
    // the profile was saved — sync the live file in first, or our stored
    // refresh token might already be invalidated by that rotation.
    if read_active(paths) == name {
        sync_back_active_profile(paths);
    }

    let file = paths.profile_file(name);
    let text = read_text(&file);
    let auth = parse_auth(text.as_deref());
    let Some(auth) = auth else {
        return Err(RefreshErr::Unusable("profile has no refresh_token stored".into()));
    };
    let Some(refresh_token) = auth.refresh_token.filter(|s| !s.is_empty()) else {
        return Err(RefreshErr::Unusable("profile has no refresh_token stored".into()));
    };
    let text = text.unwrap_or_default();

    // Validate every field we are going to rewrite BEFORE hitting the token
    // endpoint: a successful response rotates the refresh token server-side,
    // so failing to persist it afterwards would strand the profile.
    for key in ["oauth_token", "refresh_token", "expiration_time"] {
        if !has_field(&text, key) {
            return Err(RefreshErr::Unusable(format!(
                "profile file is missing the \"{key}\" field — re-login to repair it"
            )));
        }
    }

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout(Duration::from_secs(15))
        .build();
    let url = token_url();
    let cid = client_id();
    let req = agent.post(&url).set("Content-Type", "application/x-www-form-urlencoded");
    let (status, raw) = match req.send_form(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token.as_str()),
        ("client_id", cid.as_str()),
    ]) {
        Ok(resp) => {
            let status = resp.status();
            let body = resp.into_string().unwrap_or_default();
            (status, body)
        }
        Err(ureq::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            (code, body)
        }
        Err(e) => {
            return Err(RefreshErr::Other(format!("token endpoint unreachable: {e}")));
        }
    };

    if !(200..300).contains(&status) {
        let mut reason: String = raw.chars().take(180).collect();
        if let Ok(j) = serde_json::from_str::<Value>(&raw) {
            if let Some(err) = j.get("error").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                reason = match j.get("error_description").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    Some(desc) => format!("{err}: {desc}"),
                    None => err.to_string(),
                };
            }
        }
        if reason.to_ascii_lowercase().contains("invalid_grant") {
            return Err(RefreshErr::Unusable(format!(
                "{reason} — refresh token no longer accepted, re-login needed: `wsw login {name}`"
            )));
        }
        return Err(RefreshErr::Other(reason));
    }

    let data: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => return Err(RefreshErr::Other(format!("token endpoint returned invalid JSON: {e}"))),
    };
    let access_token = match data.get("access_token").and_then(|v| v.as_str()) {
        Some(t) if !t.is_empty() => t.to_string(),
        _ => return Err(RefreshErr::Other("token endpoint returned no access_token".into())),
    };
    let new_refresh = data
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let rotated_refresh_token = new_refresh.is_some();

    let expires_in = number_or(data.get("expires_in"), 3600.0);
    let now_ms = Utc::now().timestamp_millis();
    let expires_at = iso_from_ms(now_ms + (expires_in * 1000.0) as i64);

    let mut out = text.clone();
    let mut fields: Vec<(String, String)> = vec![
        ("oauth_token".into(), serde_json::to_string(&access_token).unwrap()),
        (
            "refresh_token".into(),
            serde_json::to_string(new_refresh.as_deref().unwrap_or(refresh_token.as_str())).unwrap(),
        ),
        ("expiration_time".into(), serde_json::to_string(&expires_at).unwrap()),
    ];
    if let Some(scope) = data.get("scope").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        if has_field(&out, "scopes") {
            let items: Vec<String> = scope
                .split(' ')
                .filter(|s| !s.is_empty())
                .map(|s| serde_json::to_string(s).unwrap())
                .collect();
            fields.push(("scopes".into(), format!("[ {} ]", items.join(", "))));
        }
    }
    for (key, value) in &fields {
        match replace_field(&out, key, value) {
            Some(next) => out = next,
            None => {
                return Err(RefreshErr::Unusable(format!(
                    "profile file is missing the \"{key}\" field"
                )))
            }
        }
    }

    let tmp = file.with_extension("toml.tmp");
    let bak = file.with_extension("toml.bak");
    let write_res = (|| -> std::io::Result<()> {
        fs::write(&tmp, &out)?;
        fs::copy(&file, &bak)?;
        fs::rename(&tmp, &file)?;
        Ok(())
    })();
    let _ = fs::remove_file(&tmp);
    write_res.map_err(|e| RefreshErr::Other(format!("could not persist refreshed profile: {e}")))?;

    if read_active(paths) == name {
        fs::write(&paths.auth_file, &out)
            .map_err(|e| RefreshErr::Other(format!("could not update active credential file: {e}")))?;
    }

    Ok(Refreshed {
        expires_at,
        rotated_refresh_token,
    })
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshOne {
    pub name: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in_hours: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotated_refresh_token: Option<bool>,
    pub needs_login: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RefreshReport {
    pub results: Vec<RefreshOne>,
}

impl RefreshOne {
    pub fn expires_local(&self) -> String {
        self.expires_at.as_deref().map(local_from_iso).unwrap_or_default()
    }
    pub fn hours_until(&self) -> Option<f64> {
        let exp = self.expires_at.as_deref().and_then(crate::util::parse_iso_ms)?;
        Some((exp - Utc::now().timestamp_millis()) as f64 / 3_600_000.0)
    }
}

/// Refresh every profile (or one, resolved from `target`) and report per-account.
pub fn refresh_all(paths: &Paths, target: Option<&str>) -> Result<Vec<RefreshOne>, String> {
    let names: Vec<String> = match target {
        Some(r) => vec![crate::ops::resolve_profile(paths, r)?],
        None => crate::store::list_profiles(paths),
    };
    let now_ms = Utc::now().timestamp_millis();
    let mut results = Vec::new();
    for name in names {
        match refresh_profile(paths, &name) {
            Ok(r) => {
                let _ = crate::store::clear_needs_login(paths, &name);
                let hours = crate::util::parse_iso_ms(&r.expires_at)
                    .map(|ms| js_round((ms - now_ms) as f64 / 3_600_000.0));
                results.push(RefreshOne {
                    name,
                    ok: true,
                    error: None,
                    expires_at: Some(r.expires_at),
                    expires_in_hours: hours,
                    rotated_refresh_token: Some(r.rotated_refresh_token),
                    needs_login: false,
                });
            }
            Err(e) => {
                let unusable = e.is_unusable();
                let msg = e.message().to_string();
                if unusable {
                    let code = if msg.to_ascii_lowercase().contains("invalid_grant") {
                        "invalid_grant"
                    } else {
                        "credentials_unusable"
                    };
                    let _ = crate::store::mark_needs_login(paths, &name, code);
                }
                results.push(RefreshOne {
                    name,
                    ok: false,
                    error: Some(msg),
                    expires_at: None,
                    expires_in_hours: None,
                    rotated_refresh_token: None,
                    needs_login: unusable,
                });
            }
        }
    }
    Ok(results)
}
