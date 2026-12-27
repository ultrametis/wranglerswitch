//! Profile store: credential files, metadata, active-profile marker.

use crate::auth::{parse_auth, Auth};
use crate::paths::Paths;
use crate::util::iso_now;
use serde_json::{Map, Value};
use std::fs;
use std::path::Path;

pub type Meta = Map<String, Value>;

pub fn read_text(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

pub fn list_profiles(paths: &Paths) -> Vec<String> {
    let mut out: Vec<String> = match fs::read_dir(&paths.profiles_dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
            .filter_map(|f| f.strip_suffix(".toml").map(|s| s.to_string()))
            .collect(),
        Err(_) => Vec::new(),
    };
    out.sort();
    out
}

pub fn profile_auth(paths: &Paths, name: &str) -> Option<Auth> {
    let text = read_text(&paths.profile_file(name));
    parse_auth(text.as_deref())
}

pub fn read_active(paths: &Paths) -> String {
    let name = read_text(&paths.active_file).unwrap_or_default().trim().to_string();
    if !name.is_empty() && list_profiles(paths).contains(&name) {
        name
    } else {
        String::new()
    }
}

pub fn write_active(paths: &Paths, name: &str) -> Result<(), String> {
    if let Some(parent) = paths.active_file.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&paths.active_file, name).map_err(|e| e.to_string())
}

pub fn live_auth(paths: &Paths) -> Option<Auth> {
    let text = read_text(&paths.auth_file)?;
    let parsed = parse_auth(Some(&text))?;
    // An empty oauth_token is falsy in the original JS — treat as absent.
    if parsed.oauth_token.as_deref().map(|s| !s.is_empty()).unwrap_or(false) {
        Some(parsed)
    } else {
        None
    }
}

pub fn read_meta(paths: &Paths) -> Meta {
    match read_text(&paths.meta_file)
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
    {
        Some(m) => m,
        None => Meta::new(),
    }
}

pub fn write_meta(paths: &Paths, meta: &Meta) -> Result<(), String> {
    fs::create_dir_all(&paths.profiles_dir).map_err(|e| e.to_string())?;
    let body = serde_json::to_string_pretty(&Value::Object(meta.clone())).map_err(|e| e.to_string())?;
    fs::write(&paths.meta_file, format!("{body}\n")).map_err(|e| e.to_string())
}

fn entry_of<'a>(meta: &'a Meta, name: &str) -> Option<&'a Map<String, Value>> {
    meta.get(name).and_then(|v| v.as_object())
}

pub fn set_profile_meta(paths: &Paths, name: &str, patch: &[(&str, Value)]) -> Result<(), String> {
    let mut meta = read_meta(paths);
    let mut entry = entry_of(&meta, name).cloned().unwrap_or_default();
    for (k, v) in patch {
        entry.insert((*k).to_string(), v.clone());
    }
    meta.insert(name.to_string(), Value::Object(entry));
    write_meta(paths, &meta)
}

/// Records a refresh rejection that only a fresh login can repair. Transient
/// failures (network, 5xx) are never recorded.
pub fn mark_needs_login(paths: &Paths, name: &str, code: &str) -> Result<(), String> {
    set_profile_meta(
        paths,
        name,
        &[
            ("needsLogin", Value::Bool(true)),
            ("refreshError", Value::String(code.to_string())),
            ("refreshErrorAt", Value::String(iso_now())),
        ],
    )
}

pub fn clear_needs_login(paths: &Paths, name: &str) -> Result<(), String> {
    let mut meta = read_meta(paths);
    let has_keys = entry_of(&meta, name)
        .map(|e| e.contains_key("needsLogin") || e.contains_key("refreshError") || e.contains_key("refreshErrorAt"))
        .unwrap_or(false);
    if !has_keys {
        return Ok(());
    }
    if let Some(entry) = meta.get_mut(name).and_then(|v| v.as_object_mut()) {
        entry.remove("needsLogin");
        entry.remove("refreshError");
        entry.remove("refreshErrorAt");
    }
    write_meta(paths, &meta)
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Null => false,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

pub fn needs_login(paths: &Paths, name: &str) -> bool {
    read_meta(paths)
        .get(name)
        .and_then(|v| v.get("needsLogin"))
        .map(truthy)
        .unwrap_or(false)
}

pub fn email_of(paths: &Paths, name: &str) -> Option<String> {
    read_meta(paths)
        .get(name)
        .and_then(|v| v.get("email"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

pub fn saved_at(paths: &Paths, name: &str) -> Option<String> {
    read_meta(paths)
        .get(name)
        .and_then(|v| v.get("savedAt"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// Write the live credential file back into the active profile so rotated
/// refresh tokens wrangler obtained are preserved.
pub fn sync_back_active_profile(paths: &Paths) -> bool {
    let active = read_active(paths);
    if active.is_empty() {
        return false;
    }
    let Some(live) = read_text(&paths.auth_file) else {
        return false;
    };
    let file = paths.profile_file(&active);
    let stored = read_text(&file);
    if stored.as_deref() == Some(live.as_str()) {
        return false;
    }
    fs::write(&file, live).is_ok()
}

pub fn gen_profile_name(paths: &Paths) -> String {
    let taken = list_profiles(paths);
    let mut n = taken.len() + 1;
    loop {
        let candidate = format!("account-{n}");
        if !taken.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}
