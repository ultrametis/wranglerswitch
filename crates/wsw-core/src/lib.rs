//! Core logic for wrangler-switch (`wsw`): multi-account OAuth profile store
//! for Cloudflare's wrangler CLI.
//!
//! Everything lives next to wrangler's own credential file. A "profile" is a
//! named copy of `config/default.toml`; switching swaps the whole file.

pub mod auth;
pub mod ops;
pub mod paths;
pub mod proc;
pub mod refresh;
pub mod store;
pub mod util;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use ops::{
    current, delete_profile, exec_profile, expiry_info, expiry_label, list_data, list_json, login,
    logout, refresh, rename_profile, resolve_profile, save, save_current, use_profile,
    CurrentInfo, DeleteOutcome, ExecOutcome, ListData, LogoutOutcome, ProfileInfo, RefreshOne,
    RefreshReport, RenameOutcome, SaveOutcome, SilentUi, Ui, UseOutcome,
};
pub use paths::Paths;
