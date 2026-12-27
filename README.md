# wrangler-switch (wsw)

一键切换 [wrangler](https://developers.cloudflare.com/workers/wrangler/)(Cloudflare)登录账号的命令行工具 + Iced 图形界面。零依赖(Node 18+;wrangler 本身就要装 Node),支持多账号、账号邮箱自动识别、**OAuth 令牌自动保鲜**(解决登录状态过期)。

## 原理

wrangler 的 OAuth 登录凭据存在一个文件里(Windows:`%APPDATA%\xdg.config\.wrangler\config\default.toml`;macOS/Linux:`~/.config/.wrangler/config/default.toml`;设置了 `XDG_CONFIG_HOME` 时优先用它)。

本工具把每个账号的凭据文件保存为一份命名副本(profile),切换账号 = 整文件替换。**切换走之前会把当前文件回写到原 profile**,这样 wrangler 自动轮换过的 refresh token 不会丢,切回来不用重新登录。

### 登录状态过期问题的解决:`wsw refresh`

wrangler 只在**使用时**刷新**当前**账号的 token,放在一边的 profile 会一直老化,直到 refresh token 被 Cloudflare 拒收(表现为切回旧账号时要求重新登录)。`wsw refresh` 复刻了 wrangler 自己的令牌刷新请求(公开 client_id,无秘密),直接向 `dash.cloudflare.com/oauth2/token` 续期:

- 每个账号约 1~2 秒(不启动 wrangler,`wrangler whoami` 要 20 秒起步);
- 刷新**非活跃**账号时完全不触碰当前登录;
- 活跃账号会先同步 wrangler 轮换过的最新 token,再续期,profile 和当前凭据一起更新;
- 每次写入前自动留 `.bak` 备份;refresh token 已被吊销的账号会明确提示需要重新登录。

```bash
wsw refresh          # 刷新全部 profile
wsw refresh <邮箱>    # 刷新指定 profile
```

refresh token 被 Cloudflare 拒收的账号只有重新登录能修复。这类 profile 会被记住(`needsLogin`),`wsw list` 显示 `re-login required`,切换时也会直接警告 “wrangler will report Not logged in”,而不是只打印一句成功:

```bash
wsw login <邮箱>     # 浏览器授权后覆盖同名 profile,标记自动清除
```


想无人值守保鲜,可加一条 Windows 计划任务(每天 9 点):

```bat
schtasks /Create /SC DAILY /ST 09:00 /TN "wsw refresh" /TR "cmd /c wsw refresh --all"
```

或者直接常开 GUI(见下),它会自动保鲜。

## 图形界面(Iced)

`gui/` 是一个 Rust + [Iced](https://iced.rs) 的图形前端,通过 `wsw list --json` 等命令驱动同一套 CLI 逻辑(不经 shell,固定 `node + 构建时烘焙的脚本绝对路径`):

```bash
cd gui
cargo build --release          # 首次编译需要几分钟
cargo run --release            # 或直接运行 target/release/wsw-gui.exe
```

release 版是纯 GUI 程序(启动无控制台黑窗),并内置程序图标(资源管理器/任务栏/窗口左上角);debug 版保留控制台便于开发。

功能:

- 账号卡片列表:邮箱、剩余有效期(临期橙色 / 已过期红色)、当前账号高亮;refresh token 失效的账号卡片直接标红提示重新登录;
- 一键**切换**、单个**刷新令牌**、二次确认**删除**;启动时的静默保鲜期间点击切换不会被丢弃,刷新结束会自动执行;
- **登录新账号**:点按钮 → 浏览器完成 OAuth → 自动按邮箱保存;
- **自动保鲜**(默认开启):启动时刷新全部令牌,之后每 6 小时一次 —— 挂着窗口就能保证所有账号不再过期。

`wsw-gui --check` 可无窗口自检后端连通性(用于测试)。

### 修改图标

图标由 `gui/tools/gen_icon.js` 纯代码生成(圆角深色底 + 白/橙双向交换箭头,含 16/32/48/256 多尺寸):

```bash
cd gui && node tools/gen_icon.js && cargo build --release
```

## 安装

```bash
cd wranglerswitch
npm link          # 全局安装,提供 wrangler-switch 和 wsw 两个命令
```

卸载:`npm unlink -g wrangler-switch` 或 `npm rm -g wrangler-switch`。

## 快速开始

```bash
# 1. 逐个登录每个账号(可重复多次)
wsw login      # 浏览器登录 → 工具自动调 whoami 识别账号邮箱,以邮箱作为 profile 名
wsw login      # 换下一个账号再登录

# 2. 以后切换
wsw                     # 直接回车:方向键选账号(显示邮箱),一键切换
wsw use frank@company.com   # 或用邮箱/编号直接切
wrangler whoami         # 确认当前身份
```

profile 默认以**账号邮箱**命名(如 `frank@company.com`),同一邮箱重新登录就是更新该 profile,不需要自己起名;想自定义名字也可以:`wsw login myname`。

## 全部命令

| 命令 | 说明 |
| --- | --- |
| `wsw` | 交互式选择账号(↑/↓ 移动、回车切换、数字快捷选择、q 取消),也可以选「登录新账号」 |
| `wsw list` | 列出所有 profile,`*` 标记当前账号,显示邮箱和 token 过期时间 |
| `wsw refresh [名称]` | **续期 OAuth 令牌**(全部或单个),秒级完成,不动当前登录;`--json` 机器输出 |
| `wsw use <名称\|编号>` | 切换到指定 profile,如 `wsw use frank@company.com` 或 `wsw use 2`;`--verify` 切完自动跑一次 `wrangler whoami` |
| `wsw exec <名称> -- <命令>` | **临时**用该账号执行一条命令,结束后自动恢复原登录。例:`wsw exec frank@company.com -- wrangler deploy` |
| `wsw save [名称]` | 把当前登录保存为 profile;不带名称时自动按账号邮箱命名 |
| `wsw login [名称]` | 执行 `wrangler login`,成功后自动按账号邮箱保存为 profile |
| `wsw current` | 显示当前登录的是哪个 profile、哪个邮箱 |
| `wsw rename <旧名> <新名>` | 重命名 profile |
| `wsw delete <名称\|编号>` | 删除 profile(`-y` 跳过确认) |
| `wsw logout` | 先把当前 token 回写到 profile,再执行 `wrangler logout`(profile 保留) |
| `wsw path` | 显示凭据文件、profile 目录的实际路径 |

## 注意事项

- **token 自动保鲜**:wrangler 会在 token 过期前自动刷新并改写凭据文件。本工具在每次切换/登出/exec 结束前把最新内容回写进 profile,所以 refresh token 轮换不会导致旧 profile 失效。
- **识别账号需要一点耐心**:`wsw login` / `wsw save` 自动命名依赖 `wrangler whoami`,它要冷启动 wrangler 并访问 Cloudflare API,通常需要十几到二十秒,慢网络下更久(工具给了 60 秒超时)。识别失败时会退回手动输入名称。
- **`exec` 是临时全局换人**:执行期间凭据文件被换成目标账号,这段时间内**任何终端**里的 wrangler 都会用它;结束后自动恢复。多条 exec 命令请串行执行,不要并行。
- **手动 `wrangler login` 之后**:如果你绕过本工具直接跑了 `wrangler login`(登录的是别的账号),当前 profile 标记还指向旧账号,此时切换走会把新账号的凭据误存进旧 profile。登录完请立刻 `wsw save <新名称>` 纠正标记,或始终用 `wsw login` 来登录。
- **`CLOUDFLARE_API_TOKEN` 环境变量**:设置它时 wrangler 会完全忽略 OAuth 登录文件,工具会给出警告。
- **安全**:profile 文件里是真实凭据,和 wrangler 自己的凭据文件放在同一目录(`.wrangler/profiles/`),不要提交到任何仓库、不要拷贝给别人。

## 开发

```bash
node bin/wrangler-switch.js <命令>                           # 直接运行
npm test                                                     # 集成测试(沙箱目录 + 假 token 服务器)
XDG_CONFIG_HOME=$(mktemp -d) node bin/wrangler-switch.js …   # 沙箱测试,不碰真实凭据
WSW_SKIP_WHOAMI=1 …                                          # 跳过保存时的 whoami 邮箱抓取(离线/测试)
WRANGLER_TOKEN_URL=http://127.0.0.1:… …                      # 指向假 token 服务器测试 refresh
cd gui && cargo build                                        # 构建 GUI
```
