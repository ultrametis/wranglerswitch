//! High-level operations shared by the CLI and the desktop app.

use crate::auth::Auth;
use crate::paths::Paths;
use crate::proc::{capture_whoami_email, run_wrangler, spawn_inherit};
use crate::store::{
    clear_needs_login, email_of, gen_profile_name, list_profiles, live_auth, needs_login,
    profile_auth, read_active, read_meta, read_text, set_profile_meta, sync_back_active_profile,
    write_active, write_meta,
};
use crate::util::{iso_now, js_round, local_datetime, local_from_iso, parse_iso_ms, validate_name};
use chrono::Utc;
use serde::Serialize;
use serde_json::Value;
use std::fs;

/// Callbacks for interactive-ish flows (`login`, `save`): the CLI prints and
/// prompts on the terminal, the GUI keeps them silent and uses defaults.
pub trait Ui {
    fn line(&mut self, _plain: &str) {}
    fn prompt(&mut self, _question: &str, default: &str) -> String {
        default.to_string()
    }
}

/// A UI that says nothing and accepts defaults (used by the GUI).
pub struct SilentUi;
impl Ui for SilentUi {}

fn io_msg(e: std::io::Error) -> String {
    e.to_string()
}

fn truthy_email(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string())
}

fn truthy_bool(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Null) | None => false,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// list
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileInfo {
    pub name: String,
    pub email: Option<String>,
    pub expiration_time: Option<String>,
    pub expired: Option<bool>,
    pub expires_in_hours: Option<i64>,
    pub needs_login: bool,
    pub saved_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListData {
    pub active: Option<String>,
    pub logged_in: bool,
    pub profiles: Vec<ProfileInfo>,
}

pub fn list_data(paths: &Paths) -> Result<ListData, String> {
    let active = read_active(paths);
    let meta = read_meta(paths);
    let now_ms = Utc::now().timestamp_millis();
    let profiles = list_profiles(paths)
        .into_iter()
        .map(|name| {
            let auth = profile_auth(paths, &name);
            let exp = auth
                .as_ref()
                .and_then(|a| a.expiration_time.clone())
                .filter(|s| !s.is_empty());
            let entry = meta.get(&name);
            let (expired, hours) = match exp.as_deref() {
                None => (None, None),
                Some(raw) => match parse_iso_ms(raw) {
                    None => (Some(false), None),
                    Some(ms) => (
                        Some(ms < now_ms),
                        Some(js_round((ms - now_ms) as f64 / 3_600_000.0)),
                    ),
                },
            };
            ProfileInfo {
                name: name.clone(),
                email: truthy_email(entry.and_then(|e| e.get("email"))),
                expiration_time: exp,
                expired,
                expires_in_hours: hours,
                needs_login: truthy_bool(entry.and_then(|e| e.get("needsLogin"))),
                saved_at: truthy_email(entry.and_then(|e| e.get("savedAt"))),
            }
        })
        .collect();
    Ok(ListData {
        active: if active.is_empty() { None } else { Some(active) },
        logged_in: live_auth(paths).is_some(),
        profiles,
    })
}

pub fn list_json(paths: &Paths) -> Result<String, String> {
    let data = list_data(paths)?;
    serde_json::to_string_pretty(&data).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// expiry helpers
// ---------------------------------------------------------------------------

/// `("expires <local>", Some(true))` / `("... (expired)", Some(false))` /
/// `("unknown expiry", None)` / raw string for unparseable timestamps.
pub fn expiry_info(auth: Option<&Auth>) -> (String, Option<bool>) {
    let Some(raw) = auth.and_then(|a| a.expiration_time.as_deref()).filter(|s| !s.is_empty()) else {
        return ("unknown expiry".to_string(), None);
    };
    let Some(ms) = parse_iso_ms(raw) else {
        return (raw.to_string(), None);
    };
    let ok = ms > Utc::now().timestamp_millis();
    let text = format!("expires {}", local_datetime(ms));
    if ok {
        (text, Some(true))
    } else {
        (format!("{text} (expired)"), Some(false))
    }
}

/// The `re-login required` label shown by `wsw list` for rejected tokens.
pub fn expiry_label(info: &ProfileInfo) -> (String, Option<bool>) {
    if info.needs_login {
        return ("re-login required".to_string(), Some(false));
    }
    match info.expires_in_hours {
        Some(_) => {
            let text = format!("expires {}", local_from_iso(info.expiration_time.as_deref().unwrap_or("")));
            let ok = !info.expired.unwrap_or(false);
            if ok {
                (text, Some(true))
            } else {
                (format!("{text} (expired)"), Some(false))
            }
        }
        None => {
            if let Some(raw) = info.expiration_time.as_deref().filter(|s| !s.is_empty()) {
                (raw.to_string(), None)
            } else {
                ("unknown expiry".to_string(), None)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// resolve / use
// ---------------------------------------------------------------------------

pub fn resolve_profile(paths: &Paths, reference: &str) -> Result<String, String> {
    let profiles = list_profiles(paths);
    if !reference.is_empty() && reference.bytes().all(|b| b.is_ascii_digit()) {
        let n: usize = reference.parse().unwrap_or(0);
        if n == 0 || n > profiles.len() {
            return Err(format!("no profile number {reference}"));
        }
        return Ok(profiles[n - 1].clone());
    }
    if !profiles.iter().any(|p| p == reference) {
        let saved = if profiles.is_empty() {
            "(none)".to_string()
        } else {
            profiles.join(", ")
        };
        return Err(format!("no profile \"{reference}\". Saved: {saved}"));
    }
    Ok(reference.to_string())
}

#[derive(Debug, Clone)]
pub struct UseOutcome {
    pub name: String,
    pub email: Option<String>,
    pub already: bool,
    /// The previous profile's rotated tokens were written back before swapping.
    pub synced_back: bool,
    pub expiry_text: String,
    pub expiry_ok: Option<bool>,
    pub needs_login: bool,
}

pub fn use_profile(paths: &Paths, reference: &str) -> Result<UseOutcome, String> {
    let name = resolve_profile(paths, reference)?;
    let before = read_text(&paths.auth_file);
    let was_active = read_active(paths);

    let synced_back = sync_back_active_profile(paths);

    fs::create_dir_all(&paths.config_dir).map_err(io_msg)?;
    fs::copy(paths.profile_file(&name), &paths.auth_file).map_err(io_msg)?;
    write_active(paths, &name)?;

    let after = read_text(&paths.auth_file);
    let already = before == after && was_active == name;
    let auth = profile_auth(paths, &name);
    let (expiry_text, expiry_ok) = expiry_info(auth.as_ref());
    Ok(UseOutcome {
        email: email_of(paths, &name),
        needs_login: needs_login(paths, &name),
        name,
        already,
        synced_back,
        expiry_text,
        expiry_ok,
    })
}

// ---------------------------------------------------------------------------
// save / login
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SaveOutcome {
    pub name: String,
    pub email: Option<String>,
    pub existed: bool,
}

pub fn save_current(paths: &Paths, name: &str, known_email: Option<String>) -> Result<SaveOutcome, String> {
    validate_name(name)?;
    if live_auth(paths).is_none() {
        return Err(
            "not logged in — run `wsw login` first (or `wrangler login`, then `wsw save`)".to_string(),
        );
    }
    let existed = paths.profile_file(name).exists();
    fs::create_dir_all(&paths.profiles_dir).map_err(io_msg)?;
    fs::copy(&paths.auth_file, paths.profile_file(name)).map_err(io_msg)?;
    let email = known_email
        .filter(|s| !s.is_empty())
        .or_else(|| if name.contains('@') { Some(name.to_string()) } else { capture_whoami_email() });
    let mut patch: Vec<(&str, Value)> = vec![("savedAt", Value::String(iso_now()))];
    if let Some(e) = &email {
        patch.push(("email", Value::String(e.clone())));
    }
    set_profile_meta(paths, name, &patch)?;
    // A fresh save (or the save at the end of `wsw login`) replaces whatever
    // the token endpoint previously rejected.
    clear_needs_login(paths, name)?;
    write_active(paths, name)?;
    Ok(SaveOutcome {
        name: name.to_string(),
        email,
        existed,
    })
}

pub fn save(paths: &Paths, name: Option<String>, ui: &mut dyn Ui) -> Result<SaveOutcome, String> {
    let name = match name.filter(|s| !s.is_empty()) {
        Some(n) => n,
        None => {
            ui.line("detecting the account via `wrangler whoami` (may take a while) …");
            let detected = capture_whoami_email().unwrap_or_default();
            if !detected.is_empty() {
                detected
            } else {
                ui.prompt(
                    "could not detect the account email (`wrangler whoami` timed out or failed) — name this profile manually: ",
                    &gen_profile_name(paths),
                )
            }
        }
    };
    save_current(paths, &name, None)
}

pub fn login(paths: &Paths, name: Option<String>, ui: &mut dyn Ui) -> Result<SaveOutcome, String> {
    ui.line("starting `wrangler login` — complete it in the browser; the profile is named after the account automatically");
    let code = run_wrangler(&["login"]).map_err(|_| "`wrangler login` did not complete — nothing saved".to_string())?;
    if code != 0 {
        return Err("`wrangler login` did not complete — nothing saved".to_string());
    }
    if live_auth(paths).is_none() {
        return Err("`wrangler login` reported success but no credentials were written".to_string());
    }
    let name = match name.filter(|s| !s.is_empty()) {
        Some(n) => n,
        None => {
            ui.line("identifying the account via `wrangler whoami` (may take a while) …");
            match capture_whoami_email() {
                Some(email) => {
                    ui.line(&format!("account detected: {email}"));
                    email
                }
                None => ui.prompt(
                    "could not detect the account email (`wrangler whoami` timed out or failed) — name this profile manually: ",
                    &gen_profile_name(paths),
                ),
            }
        }
    };
    save_current(paths, &name, None)
}

// ---------------------------------------------------------------------------
// delete / rename
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum DeleteOutcome {
    Cancelled,
    Deleted {
        name: String,
        was_active: bool,
        /// wrangler is still logged in with this account (live credentials exist).
        live_logged_in: bool,
    },
}

pub fn delete_profile(
    paths: &Paths,
    reference: &str,
    yes: bool,
    ui: &mut dyn Ui,
) -> Result<DeleteOutcome, String> {
    let name = resolve_profile(paths, reference)?;
    if !yes {
        let answer = ui.prompt(&format!("Delete profile \"{name}\"? [y/N] "), "");
        let a = answer.trim().to_ascii_lowercase();
        if a != "y" && a != "yes" {
            return Ok(DeleteOutcome::Cancelled);
        }
    }
    let was_active = read_active(paths);
    fs::remove_file(paths.profile_file(&name)).map_err(io_msg)?;
    let mut meta = read_meta(paths);
    if meta.remove(&name).is_some() {
        write_meta(paths, &meta)?;
    }
    if was_active == name {
        write_active(paths, "")?;
    }
    let is_active = was_active == name;
    let live_logged_in = is_active && live_auth(paths).is_some();
    Ok(DeleteOutcome::Deleted {
        name,
        was_active: is_active,
        live_logged_in,
    })
}

#[derive(Debug, Clone)]
pub struct RenameOutcome {
    pub old_name: String,
    pub new_name: String,
}

pub fn rename_profile(paths: &Paths, old_ref: &str, new_name: &str) -> Result<RenameOutcome, String> {
    let old_name = resolve_profile(paths, old_ref)?;
    validate_name(new_name)?;
    if list_profiles(paths).iter().any(|p| p == new_name) {
        return Err(format!("profile \"{new_name}\" already exists"));
    }
    let was_active = read_active(paths);
    fs::create_dir_all(&paths.profiles_dir).map_err(io_msg)?;
    fs::rename(paths.profile_file(&old_name), paths.profile_file(new_name)).map_err(io_msg)?;
    let mut meta = read_meta(paths);
    if let Some(entry) = meta.remove(&old_name) {
        meta.insert(new_name.to_string(), entry);
        write_meta(paths, &meta)?;
    }
    if was_active == old_name {
        write_active(paths, new_name)?;
    }
    Ok(RenameOutcome {
        old_name,
        new_name: new_name.to_string(),
    })
}

// ---------------------------------------------------------------------------
// exec
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ExecOutcome {
    pub exit_code: i32,
    pub run_error: Option<String>,
    pub restore_error: Option<String>,
    /// `None` when restoration failed; otherwise the profile name restored
    /// (empty string = no login restored).
    pub restored_to: Option<String>,
}

/// Run one command with `name` installed as the live login, then restore the
/// previous credentials. The credential file is global, so calls must be
/// serialized by the caller.
pub fn exec_with_profile(paths: &Paths, name: &str, cmd_args: &[String]) -> ExecOutcome {
    let prev_active = read_active(paths);
    let prev_live = read_text(&paths.auth_file);
    sync_back_active_profile(paths);

    let setup = (|| -> Result<(), String> {
        fs::create_dir_all(&paths.config_dir).map_err(io_msg)?;
        fs::copy(paths.profile_file(name), &paths.auth_file).map_err(io_msg)?;
        write_active(paths, name)
    })();
    let (exit_code, run_error) = match setup {
        Err(e) => (1, Some(e)),
        Ok(()) => {
            let res = match spawn_inherit(cmd_args) {
                Ok(code) => (code, None),
                Err(e) => (1, Some(e)),
            };
            // Capture refresh-token rotations the command may have caused.
            if paths.auth_file.exists() {
                let _ = fs::copy(&paths.auth_file, paths.profile_file(name));
            }
            res
        }
    };

    let restore = (|| -> Result<(), String> {
        match &prev_live {
            Some(text) => fs::write(&paths.auth_file, text).map_err(io_msg)?,
            None => {
                if paths.auth_file.exists() {
                    fs::remove_file(&paths.auth_file).map_err(io_msg)?;
                }
            }
        }
        write_active(paths, &prev_active)
    })();
    let (restored_to, restore_error) = match restore {
        Ok(()) => (Some(prev_active), None),
        Err(e) => (None, Some(e)),
    };

    ExecOutcome {
        exit_code,
        run_error,
        restore_error,
        restored_to,
    }
}

pub fn exec_profile(paths: &Paths, reference: &str, cmd_args: &[String]) -> Result<(String, ExecOutcome), String> {
    let name = resolve_profile(paths, reference)?;
    let outcome = exec_with_profile(paths, &name, cmd_args);
    Ok((name, outcome))
}

// ---------------------------------------------------------------------------
// current / logout
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CurrentInfo {
    pub logged_in: bool,
    pub active: String,
    pub email: Option<String>,
    pub expiry_text: String,
    pub expiry_ok: Option<bool>,
}

pub fn current(paths: &Paths) -> CurrentInfo {
    let active = read_active(paths);
    let live = live_auth(paths);
    match live {
        None => CurrentInfo {
            logged_in: false,
            active,
            email: None,
            expiry_text: String::new(),
            expiry_ok: None,
        },
        Some(auth) => {
            let (expiry_text, expiry_ok) = expiry_info(Some(&auth));
            let email = if active.is_empty() { None } else { email_of(paths, &active) };
            CurrentInfo {
                logged_in: true,
                active,
                email,
                expiry_text,
                expiry_ok,
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct LogoutOutcome {
    pub synced_back: bool,
    pub ok: bool,
}

pub fn logout(paths: &Paths) -> LogoutOutcome {
    let synced_back = sync_back_active_profile(paths);
    let ok = matches!(run_wrangler(&["logout"]), Ok(0));
    let _ = write_active(paths, "");
    LogoutOutcome { synced_back, ok }
}

pub use crate::refresh::{refresh_all as refresh, RefreshOne, RefreshReport};
