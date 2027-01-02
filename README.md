<div align="center">
  <img src="gui/assets/icon.png" width="120" alt="wsw logo" />
  <h1>wsw</h1>
  <p><strong>Switch between multiple wrangler (Cloudflare) logins in one click.</strong><br />
  一键切换多个 wrangler（Cloudflare）登录账号，并自动保鲜 OAuth 令牌。</p>
  <p>
    <img alt="Rust 1.96+" src="https://img.shields.io/badge/Rust-1.96%2B-000000?logo=rust&logoColor=white" />
    <img alt="CPUI 0.4.3" src="https://img.shields.io/badge/UI-CPUI%200.4.3-133A39" />
    <img alt="Windows 10 / 11" src="https://img.shields.io/badge/Platform-Windows%2010%20%7C%2011-0078D6?logo=windows&logoColor=white" />
  </p>
  <p><a href="#中文">简体中文</a> · <a href="#english">English</a></p>
</div>

---

## 中文

`wsw`（wrangler-switch）是一个用 Rust 编写的 wrangler 多账号管理工具：命令行 `wsw` + 桌面端 `wsw-gui`（基于 **CPUI 0.4.3**，纯 CPU 渲染的立即模式 GUI，不依赖 GPU）。wrangler 的 OAuth 凭据只存一份文件，本工具把每个账号保存为一份命名副本（profile）并按需换入换出，切换账号不再需要重新登录。

### 功能特性

- **多账号 profile**：每个账号的凭据保存为 `profiles/<名称>.toml`，切换账号 = 整文件替换；切换前会把 wrangler 轮换过的最新 token 回写到原 profile，切回来不用重新登录。
- **自动识别邮箱**：`wsw save` / `wsw login` 通过 `wrangler whoami` 自动按账号邮箱命名 profile（最长 60 秒超时，失败时退回手动命名）。
- **OAuth 令牌保鲜**：`wsw refresh` 直接向 Cloudflare token 端点续期，不启动 wrangler，每个账号约 1~2 秒；刷新非活跃账号时完全不触碰当前登录，活跃账号同时更新 profile 与 `config/default.toml`。
- **失效标记 `needsLogin`**：refresh token 被拒收（`invalid_grant`）的账号会被记住，`wsw list` 显示 `re-login required`，切换时直接警告；重新 `wsw login <名称>` 或 `wsw save <名称>` 即自动清除。网络抖动 / 5xx 等临时失败不会误标。
- **安全写入**：刷新时先校验字段再请求端点；写回顺序固定为「写 `.tmp` → 备份 `.bak` → 原子 rename」，避免刷新成功后凭据丢失。
- **临时换号执行**：`wsw exec <名称> -- <命令>` 用指定账号执行一条命令，结束后自动恢复原登录，并捕获执行期间被轮换的 token。
- **其他管理命令**：`list` / `use` / `current` / `rename` / `delete` / `logout` / `path`，`list` 与 `refresh` 支持 `--json` 机器输出。
- **交互式选择器**：直接运行 `wsw` 进入方向键菜单（↑/↓ 移动、数字快捷选择、回车切换、`q` 取消），也可以选「登录新账号」。
- **桌面端 `wsw-gui`**：账号卡片列表（邮箱、剩余有效期、当前账号高亮、失效账号标红）；一键切换、单账号刷新、删除二次确认、登录新账号；启动时静默保鲜 + 每 6 小时自动刷新全部令牌；`--check` 可无窗口自检后端。
- **纯 Rust 运行时**：CLI 与 GUI 共用 `wsw-core`，不再依赖 Node（只有 `wrangler` 自身仍需要 Node.js）。

### 安全边界

- profile 文件与 wrangler 自己的凭据放在同一目录（`.wrangler/profiles/`），属于真实凭据，不要提交到任何仓库或拷贝给别人。
- 终端输出只显示 token 前 6 位（`token access…`），不会打印完整凭据。
- 刷新只向 `https://dash.cloudflare.com/oauth2/token`（可用 `WRANGLER_TOKEN_URL` 覆盖，用于测试）发送公开的 `client_id` 与 `refresh_token`，不含任何客户端密钥。
- `exec` 期间凭据文件是全局共享的：这段时间内任何终端里的 wrangler 都会使用目标账号，命令结束后自动恢复；请串行执行多条 `exec`。
- 若环境设置了 `CLOUDFLARE_API_TOKEN`，wrangler 会忽略 OAuth 登录，工具会给出 warning。

### 环境要求

- Windows 10 / 11（主要支持与验证平台；代码包含 macOS / Linux 分支，但未实测）
- Rust 1.96+ 与 Cargo（已验证 rustc 1.96 MSVC 工具链）
- 已安装并能运行 `wrangler`（由 Node.js / npm 提供）
- 构建 Windows 图标需要 Windows SDK 的 `rc.exe`

### 构建与测试

```powershell
git clone https://github.com/ultrametis/wranglerswitch.git
cd wranglerswitch

cargo build --release                  # CLI → target\release\wsw.exe
cargo build --release -p wsw-gui       # 桌面端 → target\release\wsw-gui.exe
cargo test --workspace                 # 单元测试 + CLI 集成测试（沙箱目录 + 假 token 服务器）
cargo clippy --workspace --all-targets
```

安装 CLI 到 `PATH`：

```powershell
cargo install --path crates/wsw-cli    # 安装为 wsw 命令
```

### 使用说明

#### 图形界面

1. 运行 `wsw-gui.exe`。
2. 首次使用点击 **＋ 登录新账号**，在浏览器完成 OAuth，成功后自动按邮箱保存为 profile。
3. 在账号卡片上点 **切换** 更换当前账号；点 **刷新令牌** 立即续期；点 **删除** 后需再点 **确认删除？**。
4. 保持「自动保鲜（每 6 小时）」勾选，启动时与之后每 6 小时会自动刷新全部账号令牌。
5. 无窗口自检：`wsw-gui.exe --check` 输出后端 `list --json` 结果。

#### 命令行

```powershell
# 登录多个账号（可重复执行）
wsw login
wsw login

# 查看与切换
wsw list
wsw use frank@company.com
wsw use 2

# 续期（全部或单个），以及失效账号修复
wsw refresh
wsw refresh --json
wsw login dead@example.com

# 临时用某账号执行命令，结束后自动恢复
wsw exec frank@company.com -- wrangler deploy
```

| 命令 | 说明 |
| --- | --- |
| `wsw` | 交互式选择账号（↑/↓ 移动、回车切换、数字快捷选择、`q` 取消） |
| `wsw list` | 列出所有 profile，`*` 标记当前账号，显示邮箱与 token 过期时间（`--json` 机器输出） |
| `wsw use <名称\|编号>` | 切换到指定 profile；`--verify` / `-v` 切完自动跑一次 `wrangler whoami` |
| `wsw refresh [名称]` | 续期 OAuth 令牌（全部或指定账号），`--json` 机器输出 |
| `wsw exec <名称> -- <命令> [参数...]` | 用该账号执行一条命令，结束后恢复原登录 |
| `wsw save [名称]` | 把当前登录保存为 profile；不带名称时按账号邮箱命名 |
| `wsw login [名称]` | 执行 `wrangler login`，成功后自动按邮箱保存为 profile |
| `wsw current` | 显示当前登录的 profile 与邮箱 |
| `wsw rename <旧名> <新名>` | 重命名 profile |
| `wsw delete <名称\|编号>` | 删除 profile（`-y` / `--yes` 跳过确认） |
| `wsw logout` | 先把当前 token 回写到 profile，再执行 `wrangler logout`（profile 保留） |
| `wsw path` | 显示凭据文件、profile 目录与 active 标记的实际路径 |
| `wsw version` / `wsw help` | 版本号 / 帮助 |

退出码：`0` 成功；`1` 出错或 `refresh` 存在失败账号；`exec` 透传子命令退出码；交互模式按 `Ctrl+C` 退出码 `130`。`refresh --json` 即使退出码为 `1` 也会完整输出 JSON 报告。

### 项目结构

```text
wranglerswitch/
├─ Cargo.toml                workspace：统一版本、依赖
├─ crates/
│  ├─ wsw-core/              核心逻辑（不依赖 UI）
│  │  └─ src/
│  │     ├─ paths.rs         路径解析（XDG / APPDATA，与 wrangler 一致）
│  │     ├─ auth.rs          default.toml 字段解析与单字段替换
│  │     ├─ store.rs         profile 列表、meta.json、active-profile
│  │     ├─ refresh.rs       OAuth 刷新（ureq + rustls，15s 超时）
│  │     ├─ proc.rs          wrangler / 外部命令调用（Windows 经 cmd /C）
│  │     ├─ ops.rs           list / use / save / login / delete / rename / exec…
│  │     └─ util.rs          时间格式化、名称校验、whoami 输出解析
│  └─ wsw-cli/               `wsw` 命令行
│     ├─ src/main.rs         参数解析、彩色输出、交互选择器（crossterm）
│     └─ tests/cli.rs        沙箱集成测试（假 token 服务器）
├─ gui/                      `wsw-gui` 桌面端（CPUI 0.4.3）
│  ├─ src/main.rs            立即模式界面、后台任务线程、6h 自动保鲜
│  ├─ build.rs               嵌入 icon.ico 与版本资源
│  ├─ assets/                icon.png / icon.ico / icon_32.rgba
│  └─ tools/gen_icon.js      图标生成脚本（仅生成图标时需要 Node）
└─ README.md
```

### 技术栈与测试

- **CPUI 0.4.3**：纯 CPU 渲染的立即模式 Rust GUI 框架，不依赖 GPU；界面在 `gui/src/main.rs` 中每帧重建，后台任务用 `std::thread` + `mpsc` 回传结果、每帧轮询，`request_repaint_after` 驱动刷新与 6 小时定时。
- **wsw-core**：`ureq`（rustls）做 HTTPS 刷新，`serde` / `serde_json` 读写元数据，`chrono` 处理时间；TOML 凭据文件采用手写字段扫描与替换，保证除目标字段外字节不变。
- **wsw-cli**：`crossterm` 实现 TUI 原始模式菜单与按键处理。
- **gui**：`winresource` 嵌入 `icon.ico` 作为 exe 图标；窗口 / 任务栏图标由 CPUI 直接使用 `assets/icon.png`（`Options::icon`）。
- 共 15 个测试（7 个单元测试 + 8 个 CLI 集成测试），覆盖 TOML 字段解析/替换、邮箱识别、profile 增删改查、`refresh` 轮换与 `.bak`、`invalid_grant` 标记与修复、临时 5xx 不标记、`exec` 参数转发与恢复等。

---

## English

`wsw` (wrangler-switch) is a Rust tool for managing multiple wrangler accounts: a command-line `wsw` plus a desktop app `wsw-gui` built with **CPUI 0.4.3**, an immediate-mode GUI rendered entirely on the CPU with no GPU dependency. wrangler keeps its OAuth credentials in a single file; this tool stores a named copy (profile) per account and swaps it into place, so switching accounts never requires logging in again.

### Highlights

- **Multiple profiles**: each account is saved as `profiles/<name>.toml`; switching replaces the whole credential file. Before switching away, the latest token written by wrangler is written back into the outgoing profile, so rotated refresh tokens are never lost.
- **Automatic e-mail detection**: `wsw save` / `wsw login` name the profile after the account e-mail via `wrangler whoami` (up to a 60s timeout, falls back to manual naming).
- **OAuth keep-fresh**: `wsw refresh` renews tokens straight against Cloudflare's token endpoint without spawning wrangler — about 1–2 seconds per account. Inactive profiles never touch the current login; the active profile is updated both in its profile file and in `config/default.toml`.
- **`needsLogin` flag**: profiles whose refresh token was rejected (`invalid_grant`) are remembered: `wsw list` shows `re-login required` and switching warns up front. A fresh `wsw login <name>` or `wsw save <name>` clears it. Transient failures (network errors, 5xx) never set the flag.
- **Safe writes**: required fields are validated before calling the token endpoint; writes go `.tmp` → `.bak` → atomic rename, so a successful rotation can never be stranded.
- **Temporary impersonation**: `wsw exec <name> -- <command>` runs one command as the given profile, restores the previous login afterwards, and captures tokens rotated during the run.
- **More commands**: `list` / `use` / `current` / `rename` / `delete` / `logout` / `path`, with `--json` output on `list` and `refresh`.
- **Interactive picker**: run `wsw` with no arguments for an arrow-key menu (↑/↓ move, number quick pick, Enter switch, `q` cancel), including a "login a new account" entry.
- **Desktop app `wsw-gui`**: account cards (e-mail, time remaining, active highlight, red warning for rejected tokens); one-click switch, per-account refresh, two-step delete confirmation, login; silent keep-fresh at launch and every 6 hours; `--check` runs a headless backend check.
- **Pure Rust runtime**: the CLI and GUI share `wsw-core`; no Node dependency beyond wrangler itself.

### Safety boundaries

- Profiles live next to wrangler's own credentials (`.wrangler/profiles/`) and contain real tokens — never commit them or copy them around.
- Terminal output only shows the first 6 characters of a token (`token access…`).
- Refreshing only sends the public `client_id` and `refresh_token` to `https://dash.cloudflare.com/oauth2/token` (overridable with `WRANGLER_TOKEN_URL` for tests); there is no client secret.
- During `exec`, the credential file is global: any wrangler invocation in any terminal uses the target account until the command exits and the previous login is restored. Run `exec` commands sequentially.
- If `CLOUDFLARE_API_TOKEN` is set, wrangler ignores the OAuth login; the tool prints a warning.

### Requirements

- Windows 10 / 11 (primary supported and verified platform; macOS / Linux code paths exist but are untested)
- Rust 1.96+ and Cargo (verified with rustc 1.96 MSVC)
- A working `wrangler` installation (provided by Node.js / npm)
- `rc.exe` from the Windows SDK to embed the Windows icon

### Build and test

```powershell
git clone https://github.com/ultrametis/wranglerswitch.git
cd wranglerswitch

cargo build --release                  # CLI -> target\release\wsw.exe
cargo build --release -p wsw-gui       # desktop app -> target\release\wsw-gui.exe
cargo test --workspace                 # unit tests + CLI integration tests (sandbox dir + fake token server)
cargo clippy --workspace --all-targets
```

Install the CLI on `PATH`:

```powershell
cargo install --path crates/wsw-cli    # installs the `wsw` command
```

### Usage

#### GUI

1. Run `wsw-gui.exe`.
2. Click **＋ 登录新账号** (Log in a new account) and finish OAuth in the browser; the profile is saved under the account e-mail.
3. Use **切换** (Switch) on a card to change the current account, **刷新令牌** (Refresh token) to renew immediately, and **删除** (Delete) followed by **确认删除？** (Confirm delete) to remove a profile.
4. Keep **自动保鲜（每 6 小时）** (Auto keep-fresh) checked to renew every profile at launch and every 6 hours.
5. Headless check: `wsw-gui.exe --check` prints the backend `list --json` output.

#### CLI

```powershell
# Log in multiple accounts (repeat as needed)
wsw login
wsw login

# Inspect and switch
wsw list
wsw use frank@company.com
wsw use 2

# Renew tokens (all or one), and repair a rejected profile
wsw refresh
wsw refresh --json
wsw login dead@example.com

# Run one command as a profile, then restore the previous login
wsw exec frank@company.com -- wrangler deploy
```

| Command | Description |
| --- | --- |
| `wsw` | Interactive account picker (↑/↓ move, Enter switch, number quick pick, `q` cancel) |
| `wsw list` | List profiles with `*` on the active one, e-mail and token expiry (`--json` for machine output) |
| `wsw use <name\|#>` | Switch to a profile; `--verify` / `-v` runs `wrangler whoami` afterwards |
| `wsw refresh [name]` | Renew OAuth tokens (all or one); `--json` for machine output |
| `wsw exec <name> -- <cmd> [args...]` | Run one command as that profile, then restore the previous login |
| `wsw save [name]` | Save the current login as a profile (named by account e-mail when omitted) |
| `wsw login [name]` | Run `wrangler login`, then save it (named by account e-mail) |
| `wsw current` | Show the logged-in profile and e-mail |
| `wsw rename <old> <new>` | Rename a profile |
| `wsw delete <name\|#>` | Delete a profile (`-y` / `--yes` skips confirmation) |
| `wsw logout` | Sync tokens back into the profile, then run `wrangler logout` (profiles are kept) |
| `wsw path` | Show the credential file, profile directory and active marker paths |
| `wsw version` / `wsw help` | Version / help |

Exit codes: `0` success; `1` error or at least one failed profile in `refresh`; `exec` forwards the child's exit code; `Ctrl+C` in the picker exits with `130`. `refresh --json` prints a complete JSON report even when it exits `1`.

### Project layout

```text
wranglerswitch/
├─ Cargo.toml                workspace: shared version and dependencies
├─ crates/
│  ├─ wsw-core/              core logic (no UI dependency)
│  │  └─ src/
│  │     ├─ paths.rs         path resolution (XDG / APPDATA, matching wrangler)
│  │     ├─ auth.rs          default.toml field parsing and single-field replacement
│  │     ├─ store.rs         profile listing, meta.json, active-profile
│  │     ├─ refresh.rs       OAuth refresh (ureq + rustls, 15s timeout)
│  │     ├─ proc.rs          wrangler / external command spawning (cmd /C on Windows)
│  │     ├─ ops.rs           list / use / save / login / delete / rename / exec…
│  │     └─ util.rs          time formatting, name validation, whoami output parsing
│  └─ wsw-cli/               the `wsw` command
│     ├─ src/main.rs         argument parsing, coloured output, picker (crossterm)
│     └─ tests/cli.rs        sandboxed integration tests (fake token server)
├─ gui/                      `wsw-gui` desktop app (CPUI 0.4.3)
│  ├─ src/main.rs            immediate-mode UI, worker threads, 6h keep-fresh
│  ├─ build.rs               embeds icon.ico and version resources
│  ├─ assets/                icon.png / icon.ico / icon_32.rgba
│  └─ tools/gen_icon.js      icon generator (only needed to regenerate icons)
└─ README.md
```

### Tech stack and testing

- **CPUI 0.4.3**: an immediate-mode Rust GUI framework rendered entirely on the CPU with no GPU dependency; the interface is rebuilt every frame in `gui/src/main.rs`, background jobs report back through `std::thread` + `mpsc` and are polled each frame, and `request_repaint_after` drives refreshes and the 6-hour timer.
- **wsw-core**: `ureq` (rustls) for HTTPS refresh, `serde` / `serde_json` for metadata, `chrono` for timestamps; TOML credential files are edited with a byte-preserving hand-written field scanner.
- **wsw-cli**: `crossterm` drives the raw-mode TUI menu and key handling.
- **gui**: `winresource` embeds `icon.ico` as the executable icon; CPUI uses `assets/icon.png` directly for the window / taskbar icon (`Options::icon`).
- 15 tests (7 unit + 8 CLI integration) cover TOML parsing/replacement, e-mail detection, profile CRUD, refresh rotation and `.bak`, `invalid_grant` marking and repair, transient 5xx handling, and `exec` argument forwarding and restoration.
