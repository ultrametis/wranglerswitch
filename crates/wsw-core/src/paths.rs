//! Path resolution, mirroring wrangler's xdg-app-paths lookup.
//!
//! All state lives next to wrangler's own credential file so backups stay in
//! one place and nothing has to be configured.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    pub wrangler_dir: PathBuf,
    pub config_dir: PathBuf,
    /// The live credential file wrangler reads (`config/default.toml`).
    pub auth_file: PathBuf,
    pub profiles_dir: PathBuf,
    pub active_file: PathBuf,
    pub meta_file: PathBuf,
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|s| !s.is_empty())
}

fn home_dir() -> PathBuf {
    env_nonempty("HOME")
        .or_else(|| env_nonempty("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn default_wrangler_dir() -> PathBuf {
    if let Some(xdg) = env_nonempty("XDG_CONFIG_HOME") {
        return Path::new(&xdg).join(".wrangler");
    }
    if cfg!(windows) {
        let app_data = env_nonempty("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"));
        return app_data.join("xdg.config").join(".wrangler");
    }
    home_dir().join(".config").join(".wrangler")
}

impl Paths {
    pub fn resolve() -> Self {
        Self::from_wrangler_dir(default_wrangler_dir())
    }

    pub fn from_wrangler_dir(wrangler_dir: PathBuf) -> Self {
        let config_dir = wrangler_dir.join("config");
        let auth_file = config_dir.join("default.toml");
        let profiles_dir = wrangler_dir.join("profiles");
        let active_file = wrangler_dir.join("active-profile");
        let meta_file = profiles_dir.join("meta.json");
        Paths {
            wrangler_dir,
            config_dir,
            auth_file,
            profiles_dir,
            active_file,
            meta_file,
        }
    }

    pub fn profile_file(&self, name: &str) -> PathBuf {
        self.profiles_dir.join(format!("{name}.toml"))
    }
}
