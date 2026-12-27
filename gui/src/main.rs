//! wsw-gui — GPUI desktop front-end for wrangler-switch.
//!
//! All profile logic (path resolution, credential swapping, token refresh)
//! lives in the `wsw-core` crate; this app calls it directly on the
//! background executor — no shell, no Node subprocess.

// Release builds are pure GUI: no console window is allocated on startup.
// (`--check` re-attaches the parent console so it can still print.)
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use gpui::prelude::*;
use gpui::*;
use std::time::Duration;
use wsw_core::{
    list_data, login, refresh, use_profile, ListData, Paths, ProfileInfo, RefreshOne, SilentUi,
};

/// How often "keep fresh" renews every profile's OAuth tokens while open.
const AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

fn main() {
    // Headless wiring check used by tests/scripts: exercise the backend, no window.
    if std::env::args().any(|a| a == "--check") {
        attach_parent_console();
        match wsw_core::list_json(&Paths::resolve()) {
            Ok(out) => println!("backend ok:\n{out}"),
            Err(e) => {
                eprintln!("backend error: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    Application::new().run(|cx: &mut gpui::App| {
        let bounds = WindowBounds::centered(size(px(840.), px(640.)), cx);
        let options = WindowOptions {
            window_bounds: Some(bounds),
            titlebar: Some(TitlebarOptions {
                title: Some("wrangler 账号切换".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        cx.open_window(options, |_window, cx| cx.new(WswApp::new))
            .expect("failed to open window");
        cx.activate(true);
    });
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
// Messages & app state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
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

struct WswApp {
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
}

impl WswApp {
    fn new(cx: &mut Context<Self>) -> Self {
        let app = WswApp {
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
        };
        app.spawn_auto_refresh_loop(cx);
        app.spawn_load(cx);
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
    // Background work (blocking core calls run on the background executor)
    // -----------------------------------------------------------------------

    fn spawn_load(&self, cx: &mut Context<Self>) {
        let paths = Paths::resolve();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { list_data(&paths) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(data) => {
                        let summary = idle_summary(&data);
                        let has_profiles = !data.profiles.is_empty();
                        this.data = Some(data);
                        this.load_error = None;
                        this.status = summary;
                        // keep-fresh: renew everything once per launch, without
                        // flipping the UI into a busy state.
                        if this.auto && !this.did_auto_refresh && has_profiles {
                            this.did_auto_refresh = true;
                            this.refreshing = true;
                            this.refresh_silent = true;
                            this.refresh_label.clear();
                            this.spawn_refresh(None, cx);
                        }
                    }
                    Err(e) => {
                        this.load_error = Some(e);
                        this.status.clear();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn spawn_refresh(&self, target: Option<String>, cx: &mut Context<Self>) {
        let paths = Paths::resolve();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { refresh(&paths, target.as_deref()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.on_refreshed(res, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn on_refreshed(&mut self, res: Result<Vec<RefreshOne>, String>, cx: &mut Context<Self>) {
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
                    .map_or(false, |d| !d.profiles.is_empty())
                {
                    self.status = format!("自动保鲜失败：{e}");
                }
            }
        }
        // A click made during the silent refresh is honoured now that the
        // credential files are no longer being written.
        if let Some(next) = self.pending.take() {
            self.dispatch(next, cx);
        }
    }

    fn spawn_auto_refresh_loop(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AUTO_REFRESH_INTERVAL).await;
                let alive = this
                    .update(cx, |this, cx| {
                        if this.auto && !this.is_blocked() {
                            this.refreshing = true;
                            this.refresh_silent = true;
                            this.refresh_label.clear();
                            this.spawn_refresh(None, cx);
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // UI actions
    // -----------------------------------------------------------------------

    fn dispatch(&mut self, msg: Message, cx: &mut Context<Self>) {
        match msg {
            Message::Reload => {
                self.status = "正在读取账号…".into();
                self.spawn_load(cx);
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
                cx.spawn(async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            use_profile(&paths, &target).map(|_| ()).map_err(|e| e)
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.busy.clear();
                        this.status = match res {
                            Ok(()) => format!("已切换到 {name}"),
                            Err(e) => format!("切换失败：{e}"),
                        };
                        this.spawn_load(cx);
                        cx.notify();
                    });
                })
                .detach();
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
                self.spawn_refresh(None, cx);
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
                self.spawn_refresh(Some(name), cx);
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
                cx.spawn(async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            let mut ui = SilentUi;
                            login(&paths, None, &mut ui)
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.busy.clear();
                        this.status = match res {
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
                        this.spawn_load(cx);
                        cx.notify();
                    });
                })
                .detach();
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
                cx.spawn(async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            let mut ui = SilentUi;
                            wsw_core::delete_profile(&paths, &target, true, &mut ui)
                                .map(|_| ())
                                .map_err(|e| e)
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.busy.clear();
                        this.status = match res {
                            Ok(()) => format!("已删除 {name}"),
                            Err(e) => format!("删除失败：{e}"),
                        };
                        this.spawn_load(cx);
                        cx.notify();
                    });
                })
                .detach();
            }
            Message::AutoToggle(on) => {
                self.auto = on;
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
// Data helpers (ported from the old Iced app)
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

// ---------------------------------------------------------------------------
// Palette
// ---------------------------------------------------------------------------

const COL_BG: u32 = 0x15171c;
const COL_TEXT: u32 = 0xe6e8ec;
const COL_DIM: u32 = 0xb3b3b3;
const COL_OK: u32 = 0x59d980;
const COL_WARN: u32 = 0xf2bf4d;
const COL_DANGER: u32 = 0xf26666;
const COL_CARD: u32 = 0x24262b;
const COL_CARD_BORDER: u32 = 0x33363d;
const COL_CARD_ACTIVE: u32 = 0x213d2e;
const COL_CARD_ACTIVE_BORDER: u32 = 0x3e7f5c;
const COL_CARD_DANGER: u32 = 0x402424;
const COL_CARD_DANGER_BORDER: u32 = 0x7a3a3a;
const COL_PRIMARY: u32 = 0x2f6fde;
const COL_PRIMARY_HOVER: u32 = 0x3d7ef0;
const COL_BTN: u32 = 0x2a2f38;
const COL_BTN_HOVER: u32 = 0x353c48;

fn ui_font() -> &'static str {
    if cfg!(windows) {
        "Microsoft YaHei"
    } else if cfg!(target_os = "macos") {
        "PingFang SC"
    } else {
        "Noto Sans CJK SC"
    }
}

#[derive(Clone, Copy)]
struct BtnPalette {
    bg: u32,
    hover: u32,
    fg: u32,
}

const BTN_PRIMARY: BtnPalette = BtnPalette {
    bg: COL_PRIMARY,
    hover: COL_PRIMARY_HOVER,
    fg: 0xffffff,
};
const BTN_NORMAL: BtnPalette = BtnPalette {
    bg: COL_BTN,
    hover: COL_BTN_HOVER,
    fg: 0xd7dbe2,
};
const BTN_DANGER: BtnPalette = BtnPalette {
    bg: 0xb83a3a,
    hover: 0xcc4848,
    fg: 0xffffff,
};
const BTN_MUTED: BtnPalette = BtnPalette {
    bg: 0x232830,
    hover: 0x232830,
    fg: 0x8a93a0,
};

fn button(
    id: ElementId,
    label: String,
    pal: BtnPalette,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut el = div()
        .id(id)
        .px(px(10.))
        .py(px(5.))
        .rounded(px(6.))
        .bg(rgb(pal.bg))
        .text_color(rgb(pal.fg))
        .text_size(px(13.))
        .child(label);
    if enabled {
        el = el
            .cursor_pointer()
            .hover(move |s| s.bg(rgb(pal.hover)))
            .on_click(on_click);
    } else {
        el = el.opacity(0.75);
    }
    el.into_any_element()
}

fn expiry_view(p: &ProfileInfo) -> (String, u32) {
    let (label, color) = if p.needs_login {
        ("refresh token 已失效 — 请重新登录".to_string(), COL_DANGER)
    } else {
        match p.expires_in_hours {
            Some(h) if h < 0 => ("已过期 — 需重新登录".to_string(), COL_DANGER),
            Some(h) if h < 48 => (format!("{h} 小时后过期"), COL_WARN),
            Some(h) => (format!("约 {h} 小时后过期"), COL_DIM),
            None if p.expired == Some(true) => ("已过期 — 需重新登录".to_string(), COL_DANGER),
            None => ("过期时间未知".to_string(), COL_DIM),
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
    (label, color)
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

impl Render for WswApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.is_busy();
        let header_note = if busy {
            self.busy.clone()
        } else if self.refreshing && !self.refresh_silent {
            self.refresh_label.clone()
        } else {
            String::new()
        };

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .child("wrangler 账号切换")
                    .text_size(px(22.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(COL_TEXT)),
            )
            .child(div().flex_1())
            .child(
                div()
                    .child(header_note)
                    .text_size(px(12.))
                    .text_color(rgb(COL_DIM)),
            );

        let body: AnyElement = match (&self.load_error, &self.data) {
            (Some(err), _) => div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .child(format!("读取账号失败：{err}"))
                        .text_color(rgb(COL_DANGER)),
                )
                .child(button(
                    "retry".into(),
                    "重试".into(),
                    BTN_NORMAL,
                    true,
                    cx.listener(|this, _: &ClickEvent, _window, cx| {
                        this.dispatch(Message::Reload, cx);
                        cx.notify();
                    }),
                ))
                .into_any_element(),
            (None, Some(data)) if !data.profiles.is_empty() => {
                let active = data.active.clone();
                let cards: Vec<AnyElement> = data
                    .profiles
                    .iter()
                    .enumerate()
                    .map(|(i, p)| self.profile_card(i, p, active.as_deref(), busy, cx))
                    .collect();
                div()
                    .id("profile-list")
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(2.))
                    .overflow_y_scroll()
                    .children(cards)
                    .into_any_element()
            }
            (None, Some(_)) => div()
                .child("还没有保存任何账号 — 点击下方「登录新账号」开始")
                .text_size(px(14.))
                .text_color(rgb(COL_DIM))
                .into_any_element(),
            (None, None) => div()
                .child("加载中…")
                .text_size(px(14.))
                .text_color(rgb(COL_DIM))
                .into_any_element(),
        };

        let status = div()
            .child(self.status.clone())
            .text_size(px(12.))
            .text_color(rgb(COL_DIM))
            .whitespace_normal()
            .w_full();

        let controls = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .child(button(
                "login-new".into(),
                "＋ 登录新账号".into(),
                BTN_PRIMARY,
                !busy,
                cx.listener(|this, _: &ClickEvent, _window, cx| {
                    this.dispatch(Message::LoginStart, cx);
                    cx.notify();
                }),
            ))
            .child(button(
                "refresh-all".into(),
                "↻ 刷新全部令牌".into(),
                BTN_NORMAL,
                !busy,
                cx.listener(|this, _: &ClickEvent, _window, cx| {
                    this.dispatch(Message::RefreshAll, cx);
                    cx.notify();
                }),
            ))
            .child(
                div()
                    .id("auto-toggle")
                    .flex()
                    .flex_row()
                    .items_center()
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(COL_BTN_HOVER)))
                    .text_size(px(13.))
                    .text_color(rgb(COL_DIM))
                    .child(format!(
                        "{} 自动保鲜（每 6 小时）",
                        if self.auto { "☑" } else { "☐" }
                    ))
                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                        let on = !this.auto;
                        this.dispatch(Message::AutoToggle(on), cx);
                        cx.notify();
                    })),
            )
            .child(div().flex_1());

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(16.))
            .bg(rgb(COL_BG))
            .text_color(rgb(COL_TEXT))
            .font_family(ui_font())
            .child(header)
            .child(body)
            .child(div().flex().flex_col().gap(px(8.)).child(status).child(controls))
    }
}

impl WswApp {
    fn profile_card(
        &self,
        index: usize,
        p: &ProfileInfo,
        active: Option<&str>,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_active = active == Some(p.name.as_str());
        let expired = p.expired.unwrap_or(false);
        let needs_login = p.needs_login;
        let name = p.name.clone();

        let (bg, border) = if is_active {
            (COL_CARD_ACTIVE, COL_CARD_ACTIVE_BORDER)
        } else if expired || needs_login {
            (COL_CARD_DANGER, COL_CARD_DANGER_BORDER)
        } else {
            (COL_CARD, COL_CARD_BORDER)
        };

        let marker = div()
            .child(if is_active { "●" } else { "○" })
            .text_size(px(14.))
            .text_color(rgb(if is_active { COL_OK } else { COL_DIM }));

        let name_el = div()
            .child(name.clone())
            .text_size(px(16.))
            .font_weight(FontWeight::BOLD)
            .text_color(rgb(COL_TEXT));

        let email_el = div()
            .child(p.email.clone().unwrap_or_default())
            .text_size(px(12.))
            .text_color(rgb(COL_DIM));

        let (expiry_label, expiry_color) = expiry_view(p);
        let expiry_el = div()
            .child(expiry_label)
            .text_size(px(12.))
            .text_color(rgb(expiry_color));

        let use_btn = if is_active {
            button(
                ("use", index).into(),
                "当前账号".into(),
                BTN_MUTED,
                false,
                |_, _, _| {},
            )
        } else {
            let target = name.clone();
            button(
                ("use", index).into(),
                "切换".into(),
                BTN_PRIMARY,
                !busy,
                cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    this.dispatch(Message::Use(target.clone()), cx);
                    cx.notify();
                }),
            )
        };

        let refresh_target = name.clone();
        let refresh_btn = button(
            ("refresh-one", index).into(),
            "刷新令牌".into(),
            BTN_NORMAL,
            !busy,
            cx.listener(move |this, _: &ClickEvent, _window, cx| {
                this.dispatch(Message::RefreshOne(refresh_target.clone()), cx);
                cx.notify();
            }),
        );

        let armed = self.armed_delete.as_deref() == Some(name.as_str());
        let delete_btn = if armed {
            let target = name.clone();
            button(
                ("delete-confirm", index).into(),
                "确认删除？".into(),
                BTN_DANGER,
                !busy,
                cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    this.dispatch(Message::DeleteConfirm(target.clone()), cx);
                    cx.notify();
                }),
            )
        } else {
            let target = name.clone();
            button(
                ("delete-arm", index).into(),
                "删除".into(),
                BTN_NORMAL,
                !busy,
                cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    this.dispatch(Message::DeleteArm(target.clone()), cx);
                    cx.notify();
                }),
            )
        };

        let top = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(marker)
            .child(name_el)
            .child(email_el)
            .child(div().flex_1())
            .child(expiry_el);

        let actions = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .child(div().flex_1())
            .child(use_btn)
            .child(refresh_btn)
            .child(delete_btn);

        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .rounded(px(8.))
            .bg(rgb(bg))
            .border_1()
            .border_color(rgb(border))
            .child(top)
            .child(actions)
            .into_any_element()
    }
}
