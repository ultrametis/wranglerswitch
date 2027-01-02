//! wsw-gui — CPUI desktop front-end for wrangler-switch.
//!
//! Built on CPUI 0.4.3, an immediate-mode GUI rendered entirely on the CPU
//! (no GPU dependency). All profile logic lives in the `wsw-core` crate and is
//! called directly on background threads — no shell, no Node subprocess.

// Release builds are pure GUI: no console window is allocated on startup.
// (`--check` re-attaches the parent console so it can still print.)
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use cpui::{App, Bitmap, Color, Options, Style, Theme, Ui};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use wsw_core::{
    list_data, login, refresh, use_profile, ListData, Paths, ProfileInfo, RefreshOne, SilentUi,
};

/// How often "keep fresh" renews every profile's OAuth tokens while open.
const AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

fn logo_bitmap() -> Option<Bitmap> {
    Bitmap::from_png(include_bytes!("../assets/icon.png")).ok()
}

fn main() -> std::process::ExitCode {
    // Headless wiring check used by tests/scripts: exercise the backend, no window.
    if std::env::args().any(|a| a == "--check") {
        attach_parent_console();
        match wsw_core::list_json(&Paths::resolve()) {
            Ok(out) => println!("backend ok:\n{out}"),
            Err(e) => {
                eprintln!("backend error: {e}");
                return std::process::ExitCode::FAILURE;
            }
        }
        return std::process::ExitCode::SUCCESS;
    }

    let light = Theme::light()
        .with_accent(Color::hex(0x2563eb))
        .with_radius(8.0);
    let dark = Theme::dark()
        .with_accent(Color::hex(0x3b82f6))
        .with_radius(8.0);
    let mut options = Options::new("wrangler 账号切换")
        .size(860, 660)
        .min_size(620, 440)
        .centered()
        .themes(light, dark);
    if let Some(icon) = logo_bitmap() {
        options = options.icon(icon);
    }
    match cpui::run(options, WswApp::new()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("启动图形界面失败: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn attach_parent_console() {
    // With windows_subsystem = "windows" there is no console of our own;
    // attach to the launching terminal's console (if any) so --check can print.
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(
            windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }
}

#[cfg(not(windows))]
fn attach_parent_console() {}

// ---------------------------------------------------------------------------
// Background jobs (plain threads + mpsc; polled once per frame)
// ---------------------------------------------------------------------------

enum Message {
    Reload,
    Use(String),
    RefreshAll,
    RefreshOne(String),
    LoginStart,
    DeleteArm(String),
    DeleteConfirm(String),
    AutoToggle(bool),
}

enum JobResult {
    Loaded(Result<ListData, String>),
    Used { name: String, res: Result<(), String> },
    Refreshed(Result<Vec<RefreshOne>, String>),
    LoggedIn(Result<wsw_core::SaveOutcome, String>),
    Deleted { name: String, res: Result<(), String> },
}

struct WswApp {
    logo: Option<Bitmap>,
    data: Option<ListData>,
    load_error: Option<String>,
    /// "" = idle; otherwise a human label of the running job (disables buttons)
    busy: String,
    /// A token refresh is running. Automatic refreshes stay silent (no busy
    /// label, no dimmed buttons) so the first paint and the 6-hour tick do not
    /// make the window flicker.
    refreshing: bool,
    refresh_silent: bool,
    /// Header hint for user-initiated refreshes (silent ones show nothing).
    refresh_label: String,
    status: String,
    auto: bool,
    armed_delete: Option<String>,
    did_auto_refresh: bool,
    /// A switch/login/delete that arrived while a refresh was running. Silent
    /// refreshes do not dim the buttons, so a click must be deferred rather
    /// than dropped.
    pending: Option<Message>,
    job_rx: Option<Receiver<JobResult>>,
    next_auto: Option<Instant>,
}

impl WswApp {
    fn new() -> Self {
        let mut app = WswApp {
            logo: logo_bitmap(),
            data: None,
            load_error: None,
            busy: String::new(),
            refreshing: false,
            refresh_silent: false,
            refresh_label: String::new(),
            status: "正在读取账号…".into(),
            auto: true,
            armed_delete: None,
            did_auto_refresh: false,
            pending: None,
            job_rx: None,
            next_auto: Some(Instant::now() + AUTO_REFRESH_INTERVAL),
        };
        app.start_load();
        app
    }

    fn is_busy(&self) -> bool {
        !self.busy.is_empty()
    }

    /// Exclusive work in progress. Silent refreshes do not dim the UI but must
    /// still not race with switches, logins or deletes on the credential files.
    fn is_blocked(&self) -> bool {
        self.is_busy() || self.refreshing
    }

    // -----------------------------------------------------------------------
    // Worker plumbing
    // -----------------------------------------------------------------------

    fn spawn_job(&mut self, f: impl FnOnce() -> JobResult + Send + 'static) {
        let (tx, rx) = channel();
        self.job_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
    }

    fn pump(&mut self) {
        let Some(rx) = self.job_rx.take() else { return };
        match rx.try_recv() {
            Ok(result) => self.on_job(result),
            Err(TryRecvError::Empty) => self.job_rx = Some(rx),
            Err(TryRecvError::Disconnected) => {
                self.busy.clear();
                self.refreshing = false;
                self.refresh_label.clear();
                self.status = "后台任务异常退出".into();
            }
        }
    }

    fn on_job(&mut self, result: JobResult) {
        match result {
            JobResult::Loaded(res) => self.on_loaded(res),
            JobResult::Used { name, res } => {
                self.busy.clear();
                self.status = match res {
                    Ok(()) => format!("已切换到 {name}"),
                    Err(e) => format!("切换失败：{e}"),
                };
                self.start_load();
            }
            JobResult::Refreshed(res) => self.on_refreshed(res),
            JobResult::LoggedIn(res) => {
                self.busy.clear();
                self.status = match res {
                    Ok(out) => {
                        let email = out
                            .email
                            .as_deref()
                            .filter(|e| *e != out.name)
                            .map(|e| format!(" <{e}>"))
                            .unwrap_or_default();
                        format!("登录成功 — 已保存为 {}{email}", out.name)
                    }
                    Err(e) => format!("登录未完成：{e}"),
                };
                self.start_load();
            }
            JobResult::Deleted { name, res } => {
                self.busy.clear();
                self.status = match res {
                    Ok(()) => format!("已删除 {name}"),
                    Err(e) => format!("删除失败：{e}"),
                };
                self.start_load();
            }
        }
    }

    fn start_load(&mut self) {
        let paths = Paths::resolve();
        self.spawn_job(move || JobResult::Loaded(list_data(&paths)));
    }

    fn start_refresh(&mut self, target: Option<String>) {
        let paths = Paths::resolve();
        self.spawn_job(move || JobResult::Refreshed(refresh(&paths, target.as_deref())));
    }

    fn on_loaded(&mut self, res: Result<ListData, String>) {
        match res {
            Ok(data) => {
                let summary = idle_summary(&data);
                let has_profiles = !data.profiles.is_empty();
                self.data = Some(data);
                self.load_error = None;
                self.status = summary;
                // keep-fresh: renew everything once per launch, without
                // flipping the UI into a busy state.
                if self.auto && !self.did_auto_refresh && has_profiles {
                    self.did_auto_refresh = true;
                    self.refreshing = true;
                    self.refresh_silent = true;
                    self.refresh_label.clear();
                    self.start_refresh(None);
                }
            }
            Err(e) => {
                self.load_error = Some(e);
                self.status.clear();
            }
        }
    }

    fn on_refreshed(&mut self, res: Result<Vec<RefreshOne>, String>) {
        self.busy.clear();
        self.refreshing = false;
        self.refresh_label.clear();
        let silent = std::mem::take(&mut self.refresh_silent);
        match res {
            Ok(results) => {
                // Patch the cards in place instead of reloading the whole list.
                apply_refresh(&mut self.data, &results);
                let ok = results.iter().filter(|r| r.ok).count();
                let total = results.len();
                let failed: Vec<&RefreshOne> = results.iter().filter(|r| !r.ok).collect();
                if !silent {
                    let mut lines = vec![format!("令牌刷新完成：{ok}/{total} 成功")];
                    for r in &failed {
                        lines.push(format!(
                            "✗ {} — {}",
                            r.name,
                            r.error.as_deref().unwrap_or("未知错误")
                        ));
                    }
                    self.status = lines.join("\n");
                } else {
                    if let Some(data) = self.data.as_ref() {
                        self.status = idle_summary(data);
                    }
                    let need_login = results.iter().filter(|r| r.needs_login).count();
                    if need_login == 0 && !failed.is_empty() {
                        self.status = format!(
                            "自动保鲜：{} 个账号刷新失败（网络问题，可稍后重试）",
                            failed.len()
                        );
                    }
                }
            }
            Err(e) => {
                if !silent {
                    self.status = format!("刷新失败：{e}");
                } else if self
                    .data
                    .as_ref()
                    .is_some_and(|d| !d.profiles.is_empty())
                {
                    self.status = format!("自动保鲜失败：{e}");
                }
            }
        }
        // A click made during the silent refresh is honoured now that the
        // credential files are no longer being written.
        if let Some(next) = self.pending.take() {
            self.dispatch(next);
        }
    }

    fn auto_tick(&mut self) {
        if !self.auto {
            return;
        }
        let Some(at) = self.next_auto else { return };
        if Instant::now() < at {
            return;
        }
        self.next_auto = Some(Instant::now() + AUTO_REFRESH_INTERVAL);
        if self.is_blocked() {
            return;
        }
        self.refreshing = true;
        self.refresh_silent = true;
        self.refresh_label.clear();
        self.start_refresh(None);
    }

    // -----------------------------------------------------------------------
    // UI actions
    // -----------------------------------------------------------------------

    fn dispatch(&mut self, msg: Message) {
        match msg {
            Message::Reload => {
                self.status = "正在读取账号…".into();
                self.start_load();
            }
            Message::Use(name) => {
                if self.is_busy() {
                    return;
                }
                if self.refreshing {
                    // Do not throw the click away: run it when refresh ends.
                    self.status = format!("正在刷新令牌，完成后自动切换到 {name}…");
                    self.pending = Some(Message::Use(name));
                    return;
                }
                self.busy = format!("正在切换到 {name}…");
                let paths = Paths::resolve();
                let target = name.clone();
                self.spawn_job(move || JobResult::Used {
                    name: target.clone(),
                    res: use_profile(&paths, &target).map(|_| ()),
                });
            }
            Message::RefreshAll => {
                if self.is_busy() {
                    return;
                }
                if self.refreshing {
                    // Promote the running (usually silent) refresh so its
                    // completion prints a report.
                    self.refresh_silent = false;
                    self.refresh_label = "正在刷新全部令牌…".into();
                    self.status = "正在刷新令牌，完成后会显示结果…".into();
                    return;
                }
                self.refreshing = true;
                self.refresh_silent = false;
                self.refresh_label = "正在刷新全部令牌…".into();
                self.start_refresh(None);
            }
            Message::RefreshOne(name) => {
                if self.is_busy() {
                    return;
                }
                if self.refreshing {
                    self.refresh_silent = false;
                    self.refresh_label = "正在刷新令牌…".into();
                    self.status = "正在刷新令牌，完成后会显示结果…".into();
                    return;
                }
                self.refreshing = true;
                self.refresh_silent = false;
                self.refresh_label = format!("正在刷新 {name}…");
                self.start_refresh(Some(name));
            }
            Message::LoginStart => {
                if self.is_busy() {
                    return;
                }
                if self.refreshing {
                    self.status = "正在刷新令牌，完成后自动开始登录…".into();
                    self.pending = Some(Message::LoginStart);
                    return;
                }
                self.busy = "正在登录…请完成浏览器授权（最长约 2 分钟）".into();
                let paths = Paths::resolve();
                self.spawn_job(move || {
                    let mut ui = SilentUi;
                    JobResult::LoggedIn(login(&paths, None, &mut ui))
                });
            }
            Message::DeleteArm(name) => {
                if self.is_busy() {
                    return;
                }
                self.armed_delete = if self.armed_delete.as_deref() == Some(name.as_str()) {
                    None
                } else {
                    Some(name)
                };
            }
            Message::DeleteConfirm(name) => {
                if self.is_busy() {
                    return;
                }
                if self.refreshing {
                    self.status = format!("正在刷新令牌，完成后再删除 {name}…");
                    self.pending = Some(Message::DeleteConfirm(name));
                    return;
                }
                self.armed_delete = None;
                self.busy = format!("正在删除 {name}…");
                let paths = Paths::resolve();
                let target = name.clone();
                self.spawn_job(move || {
                    let mut ui = SilentUi;
                    JobResult::Deleted {
                        name: target.clone(),
                        res: wsw_core::delete_profile(&paths, &target, true, &mut ui).map(|_| ()),
                    }
                });
            }
            Message::AutoToggle(on) => {
                self.auto = on;
                if on {
                    self.next_auto = Some(Instant::now() + AUTO_REFRESH_INTERVAL);
                }
                self.status = if on {
                    "自动保鲜已开启：启动时及每 6 小时刷新全部账号令牌".into()
                } else {
                    "自动保鲜已关闭".into()
                };
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Data helpers
// ---------------------------------------------------------------------------

fn idle_summary(data: &ListData) -> String {
    let needs_login = data.profiles.iter().filter(|p| p.needs_login).count();
    let mut summary = format!(
        "共 {} 个账号 · 当前登录：{}",
        data.profiles.len(),
        data.active.clone().unwrap_or_else(|| "（未登录）".into())
    );
    if needs_login > 0 {
        summary.push_str(&format!(
            " · {needs_login} 个账号需重新登录（refresh token 已失效）"
        ));
    }
    summary
}

/// Fold fresh token lifetimes into the already-rendered list.
fn apply_refresh(data: &mut Option<ListData>, results: &[RefreshOne]) {
    let Some(data) = data.as_mut() else { return };
    for r in results {
        let Some(profile) = data.profiles.iter_mut().find(|p| p.name == r.name) else {
            continue;
        };
        if r.ok {
            profile.needs_login = false;
            if let Some(exp) = &r.expires_at {
                profile.expiration_time = Some(exp.clone());
            }
            if let Some(hours) = r.expires_in_hours {
                profile.expires_in_hours = Some(hours);
                profile.expired = Some(hours < 0);
            }
        } else if r.needs_login {
            // Marked immediately so the card warns before the next click.
            profile.needs_login = true;
        }
    }
}

#[derive(Clone, Copy)]
enum ExpiryKind {
    Danger,
    Warn,
    Dim,
}

fn expiry_view(p: &ProfileInfo) -> (String, ExpiryKind) {
    let (label, kind) = if p.needs_login {
        (
            "refresh token 已失效 — 请重新登录".to_string(),
            ExpiryKind::Danger,
        )
    } else {
        match p.expires_in_hours {
            Some(h) if h < 0 => ("已过期 — 需重新登录".to_string(), ExpiryKind::Danger),
            Some(h) if h < 48 => (format!("{h} 小时后过期"), ExpiryKind::Warn),
            Some(h) => (format!("约 {h} 小时后过期"), ExpiryKind::Dim),
            None if p.expired == Some(true) => {
                ("已过期 — 需重新登录".to_string(), ExpiryKind::Danger)
            }
            None => ("过期时间未知".to_string(), ExpiryKind::Dim),
        }
    };
    let hint = if p.needs_login {
        String::new()
    } else {
        p.expiration_time
            .as_deref()
            .map(|iso| iso.replacen('T', " ", 1))
            .map(|s| s.chars().take(16).collect::<String>())
            .unwrap_or_default()
    };
    let label = if hint.is_empty() {
        label
    } else {
        format!("{label}（{hint}）")
    };
    (label, kind)
}

// ---------------------------------------------------------------------------
// Rendering (immediate mode: rebuilt every frame)
// ---------------------------------------------------------------------------

const REPAINT_SOON: Duration = Duration::from_millis(16);

impl WswApp {
    fn ui_header(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let busy = self.is_busy();
        let note = if busy {
            self.busy.clone()
        } else if self.refreshing && !self.refresh_silent {
            self.refresh_label.clone()
        } else {
            String::new()
        };
        ui.row()
            .w_fill()
            .px(16)
            .py(12)
            .gap(10)
            .items_center()
            .bg(t.surface)
            .children(|ui| {
                if let Some(logo) = &self.logo {
                    ui.image(logo).size(30, 30).alt("wsw logo");
                }
                ui.text("wrangler 账号切换")
                    .text_size(t.font_size_heading + 3.0)
                    .font_bold();
                ui.spacer();
                if !note.is_empty() {
                    ui.spinner().size(14);
                    ui.text(note).text_sm().muted();
                }
            });
    }

    fn ui_profile_card(
        &mut self,
        ui: &mut Ui<'_>,
        p: &ProfileInfo,
        active: Option<&str>,
        busy: bool,
    ) {
        let t = ui.theme();
        let is_active = active == Some(p.name.as_str());
        let expired = p.expired.unwrap_or(false);
        let danger = expired || p.needs_login;

        let (bg, border) = if is_active {
            if t.is_dark() {
                (Color::hex(0x1f3a2c), Color::hex(0x3e7f5c))
            } else {
                (Color::hex(0xe6f6ec), Color::hex(0x8fcda8))
            }
        } else if danger {
            if t.is_dark() {
                (Color::hex(0x3d2424), Color::hex(0x7a3a3a))
            } else {
                (Color::hex(0xfdeeee), Color::hex(0xe0a3a3))
            }
        } else {
            (t.surface, t.border)
        };

        let (expiry_label, expiry_kind) = expiry_view(p);
        let expiry_color = match expiry_kind {
            ExpiryKind::Danger => t.danger,
            ExpiryKind::Warn => t.warning,
            ExpiryKind::Dim => t.muted_foreground,
        };

        ui.container(
            Style::column()
                .w_fill()
                .p(12)
                .gap(8)
                .bg(bg)
                .border(1, border)
                .rounded(t.radius_lg),
        )
        .children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text(if is_active { "●" } else { "○" }).text_color(if is_active {
                    t.success
                } else {
                    t.muted_foreground
                });
                ui.text(&p.name).font_bold();
                if let Some(email) = p.email.as_deref().filter(|e| !e.is_empty()) {
                    ui.text(email).text_sm().muted();
                }
                ui.spacer();
                ui.text(expiry_label).text_sm().text_color(expiry_color);
            });

            ui.row().w_fill().gap(6).items_center().children(|ui| {
                ui.spacer();
                if is_active {
                    ui.button("当前账号").outline().small().disabled(true);
                } else if ui
                    .button("切换")
                    .primary()
                    .small()
                    .disabled(busy)
                    .clicked()
                {
                    self.dispatch(Message::Use(p.name.clone()));
                    ui.request_repaint_after(REPAINT_SOON);
                }
                if ui
                    .button("刷新令牌")
                    .outline()
                    .small()
                    .disabled(busy)
                    .clicked()
                {
                    self.dispatch(Message::RefreshOne(p.name.clone()));
                    ui.request_repaint_after(REPAINT_SOON);
                }
                let armed = self.armed_delete.as_deref() == Some(p.name.as_str());
                if armed {
                    if ui
                        .button("确认删除？")
                        .danger()
                        .small()
                        .disabled(busy)
                        .clicked()
                    {
                        self.dispatch(Message::DeleteConfirm(p.name.clone()));
                        ui.request_repaint_after(REPAINT_SOON);
                    }
                } else if ui
                    .button("删除")
                    .outline()
                    .small()
                    .disabled(busy)
                    .clicked()
                {
                    self.dispatch(Message::DeleteArm(p.name.clone()));
                    ui.request_repaint_after(REPAINT_SOON);
                }
            });
        });
    }

    fn ui_body(&mut self, ui: &mut Ui<'_>) {
        let load_error = self.load_error.clone();
        let profiles: Vec<ProfileInfo> = self
            .data
            .as_ref()
            .map(|d| d.profiles.clone())
            .unwrap_or_default();
        let active: Option<String> = self.data.as_ref().and_then(|d| d.active.clone());
        let loaded = self.data.is_some();
        let busy = self.is_busy();

        if let Some(err) = load_error {
            ui.column()
                .w_fill()
                .h_fill()
                .px(16)
                .py(12)
                .gap(10)
                .children(|ui| {
                    ui.alert(format!("读取账号失败：{err}")).danger();
                    if ui.button("重试").outline().clicked() {
                        self.dispatch(Message::Reload);
                        ui.request_repaint_after(REPAINT_SOON);
                    }
                });
        } else if !profiles.is_empty() {
            ui.scroll().w_fill().h_fill().children(|ui| {
                ui.column()
                    .w_fill()
                    .px(16)
                    .py(12)
                    .gap(8)
                    .children(|ui| {
                        for p in &profiles {
                            self.ui_profile_card(ui, p, active.as_deref(), busy);
                        }
                    });
            });
        } else if !loaded {
            ui.column()
                .w_fill()
                .h_fill()
                .px(16)
                .py(12)
                .children(|ui| {
                    ui.text("加载中…").muted();
                });
        } else {
            ui.column()
                .w_fill()
                .h_fill()
                .px(16)
                .py(12)
                .children(|ui| {
                    ui.empty("还没有保存任何账号")
                        .description("点击下方「登录新账号」开始");
                });
        }
    }

    fn ui_bottom(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let busy = self.is_busy();
        ui.column()
            .w_fill()
            .px(16)
            .py(12)
            .gap(8)
            .bg(t.surface)
            .children(|ui| {
                for line in self.status.lines() {
                    ui.text(line).text_sm().muted().w_fill();
                }
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if ui
                        .button("＋ 登录新账号")
                        .primary()
                        .disabled(busy)
                        .clicked()
                    {
                        self.dispatch(Message::LoginStart);
                        ui.request_repaint_after(REPAINT_SOON);
                    }
                    if ui
                        .button("↻ 刷新全部令牌")
                        .outline()
                        .disabled(busy)
                        .clicked()
                    {
                        self.dispatch(Message::RefreshAll);
                        ui.request_repaint_after(REPAINT_SOON);
                    }
                    if ui
                        .checkbox(&mut self.auto, "自动保鲜（每 6 小时）")
                        .changed()
                    {
                        let on = self.auto;
                        self.dispatch(Message::AutoToggle(on));
                        ui.request_repaint_after(REPAINT_SOON);
                    }
                    ui.spacer();
                });
            });
    }

    fn schedule_repaint(&self, ui: &mut Ui<'_>) {
        if self.job_rx.is_some() {
            ui.request_repaint_after(Duration::from_millis(80));
        }
        if self.auto {
            if let Some(at) = self.next_auto {
                let wait = at.saturating_duration_since(Instant::now());
                ui.request_repaint_after(wait.max(Duration::from_millis(50)));
            }
        }
    }
}

impl App for WswApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.pump();
        self.auto_tick();

        let t = ui.theme();
        ui.column().fill().bg(t.background).children(|ui| {
            self.ui_header(ui);
            ui.separator();
            self.ui_body(ui);
            ui.separator();
            self.ui_bottom(ui);
        });

        self.schedule_repaint(ui);
    }
}
