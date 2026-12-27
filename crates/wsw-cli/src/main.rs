//! wsw — command-line switcher for multiple wrangler (Cloudflare) logins.
//!
//! All profile logic lives in `wsw-core`; this binary is the terminal front
//! end (colours, JSON output, interactive picker).

use std::io::{self, IsTerminal, Write};
use wsw_core::ops::Ui;
use wsw_core::store::profile_auth;
use wsw_core::{
    current, delete_profile, expiry_info, expiry_label, list_data, list_json, login,
    logout, refresh, rename_profile, resolve_profile, save, use_profile, DeleteOutcome, Paths,
    RefreshReport, VERSION,
};

// ---------------------------------------------------------------------------
// Colours (ANSI only when stdout is a terminal, mirroring the JS CLI)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Palette {
    tty: bool,
}

impl Palette {
    fn new() -> Self {
        Palette {
            tty: io::stdout().is_terminal(),
        }
    }
    fn paint(&self, code: &str, s: &str) -> String {
        if self.tty {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    fn cyan(&self, s: &str) -> String {
        self.paint("36", s)
    }
    fn green(&self, s: &str) -> String {
        self.paint("32", s)
    }
    fn yellow(&self, s: &str) -> String {
        self.paint("33", s)
    }
    fn red(&self, s: &str) -> String {
        self.paint("31", s)
    }
    fn dim(&self, s: &str) -> String {
        self.paint("2", s)
    }
    fn bold(&self, s: &str) -> String {
        self.paint("1", s)
    }
}

fn info(msg: &str) {
    println!("{msg}");
}

fn die(p: &Palette, msg: &str) -> i32 {
    eprintln!("{} {}", p.red("error:"), msg);
    1
}

fn warn_env_override(p: &Palette) {
    if std::env::var("CLOUDFLARE_API_TOKEN")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
    {
        println!(
            "{} CLOUDFLARE_API_TOKEN is set in your environment — wrangler will use it and ignore the OAuth login entirely.",
            p.yellow("warning:")
        );
    }
}

/// Terminal `Ui` implementation: dim informational lines, stdin prompts.
struct TermUi<'a> {
    p: &'a Palette,
}

impl Ui for TermUi<'_> {
    fn line(&mut self, plain: &str) {
        println!("{}", self.p.dim(plain));
    }
    fn prompt(&mut self, question: &str, default: &str) -> String {
        print!("{question}");
        let _ = io::stdout().flush();
        let mut s = String::new();
        let n = io::stdin().read_line(&mut s).unwrap_or(0);
        if n == 0 {
            return default.to_string();
        }
        let t = s.trim();
        if t.is_empty() {
            default.to_string()
        } else {
            t.to_string()
        }
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

fn cmd_list_json(paths: &Paths, p: &Palette) -> i32 {
    match list_json(paths) {
        Ok(s) => {
            println!("{s}");
            0
        }
        Err(e) => die(p, &e),
    }
}

fn cmd_list(paths: &Paths, p: &Palette) -> i32 {
    let data = match list_data(paths) {
        Ok(d) => d,
        Err(e) => return die(p, &e),
    };
    let live = data.logged_in;
    info(&p.bold(&format!(
        "Profiles ({}) — {}",
        data.profiles.len(),
        paths.profiles_dir.display()
    )));
    if data.profiles.is_empty() {
        info(&p.dim("  (none yet)"));
        info("");
        info(&format!("Create one from the current login: {}", p.cyan("wsw save <name>")));
        info(&format!("Or log in a new account:        {}", p.cyan("wsw login <name>")));
    }
    for prof in &data.profiles {
        let mark = if Some(prof.name.as_str()) == data.active.as_deref() && live {
            p.green("*")
        } else {
            " ".to_string()
        };
        let (text, ok) = expiry_label(prof);
        let expiry = if prof.needs_login {
            p.red(&text)
        } else {
            match ok {
                Some(false) => p.red(&text),
                Some(true) => p.green(&text),
                None => p.dim(&text),
            }
        };
        let email = match &prof.email {
            Some(e) if e != &prof.name => p.dim(&format!("{e:<28}")),
            _ => String::new(),
        };
        let hint = profile_auth(paths, &prof.name)
            .as_ref()
            .filter(|a| a.oauth_token.as_deref().map(|t| !t.is_empty()).unwrap_or(false))
            .map(|a| {
                let short: String = a.oauth_token.as_deref().unwrap_or("").chars().take(6).collect();
                p.dim(&format!("token {short}…"))
            })
            .unwrap_or_default();
        info(&format!(
            "  {} {}{} {}  {}",
            mark,
            p.bold(&format!("{:<28}", prof.name)),
            if email.is_empty() { String::new() } else { format!(" {email}") },
            expiry,
            hint
        ));
    }
    info("");
    let state = if live {
        "logged in".to_string()
    } else {
        p.yellow("not logged in")
    };
    let as_profile = match &data.active {
        Some(a) => p.dim(&format!(" as profile \"{a}\"")),
        None => String::new(),
    };
    info(&format!("{state}{as_profile}"));
    if data.profiles.iter().any(|x| x.needs_login) {
        info(&p.dim(
            "re-login required profiles have a rejected refresh token — repair with `wsw login <name>`",
        ));
    }
    0
}

fn whoami(p: &Palette) {
    match wsw_core::proc::run_wrangler(&["whoami"]) {
        Ok(0) => {}
        _ => println!("{}", p.yellow("`wrangler whoami` failed — the switch itself is done.")),
    }
}

fn cmd_use(paths: &Paths, reference: &str, verify: bool, p: &Palette) -> i32 {
    let out = match use_profile(paths, reference) {
        Ok(o) => o,
        Err(e) => return die(p, &e),
    };
    if out.synced_back {
        info(&p.dim("refreshed tokens of the previous profile saved back"));
    }
    if out.already {
        info(&p.dim(&format!("already on profile \"{}\" — nothing to do", out.name)));
        return 0;
    }
    let email_part = match &out.email {
        Some(e) if e != &out.name => p.dim(&format!(" <{e}>")),
        _ => String::new(),
    };
    println!(
        "{} switched to {}{}{}",
        p.green("✔"),
        p.bold(&out.name),
        email_part,
        p.dim(&format!(" ({})", out.expiry_text))
    );
    if out.needs_login {
        println!(
            "{} this profile's refresh token was rejected — wrangler will report \"Not logged in\". Re-login with: {}",
            p.yellow("warning:"),
            p.cyan(&format!("wsw login {}", out.name))
        );
    }
    warn_env_override(p);
    if verify {
        println!("{}", p.dim("--- wrangler whoami ---"));
        whoami(p);
    } else {
        println!("{}", p.dim("confirm with: wrangler whoami"));
    }
    0
}

fn print_saved(out: &wsw_core::SaveOutcome, p: &Palette) {
    let verb = if out.existed {
        "updated"
    } else {
        "saved current login as"
    };
    let email = match &out.email {
        Some(e) if e != &out.name => p.dim(&format!(" <{e}>")),
        _ => String::new(),
    };
    println!("{} {} profile {}{}", p.green("✔"), verb, p.bold(&out.name), email);
}

fn cmd_save(paths: &Paths, name: Option<String>, p: &Palette) -> i32 {
    let mut ui = TermUi { p };
    match save(paths, name, &mut ui) {
        Ok(out) => {
            print_saved(&out, p);
            0
        }
        Err(e) => die(p, &e),
    }
}

fn cmd_login(paths: &Paths, name: Option<String>, p: &Palette) -> i32 {
    let mut ui = TermUi { p };
    match login(paths, name, &mut ui) {
        Ok(out) => {
            print_saved(&out, p);
            0
        }
        Err(e) => die(p, &e),
    }
}

fn cmd_delete(paths: &Paths, reference: &str, yes: bool, p: &Palette) -> i32 {
    let mut ui = TermUi { p };
    match delete_profile(paths, reference, yes, &mut ui) {
        Ok(DeleteOutcome::Cancelled) => {
            info(&p.dim("cancelled"));
            0
        }
        Ok(DeleteOutcome::Deleted {
            name,
            live_logged_in,
            ..
        }) => {
            println!("{} deleted profile {}", p.green("✔"), p.bold(&name));
            if live_logged_in {
                println!(
                    "{} wrangler is still logged in with this account — its rotated tokens are no longer saved anywhere. Run `wsw save <name>` to keep it, or `wsw logout` to sign out.",
                    p.yellow("note:")
                );
            }
            0
        }
        Err(e) => die(p, &e),
    }
}

fn cmd_current(paths: &Paths, p: &Palette) -> i32 {
    let c = current(paths);
    if !c.logged_in {
        let suffix = if c.active.is_empty() {
            String::new()
        } else {
            p.dim(&format!(" (profile \"{}\" has no live session)", c.active))
        };
        info(&format!("not logged in{suffix}"));
        warn_env_override(p);
        return 0;
    }
    let as_profile = if c.active.is_empty() {
        p.dim(" (not tracked to a profile)")
    } else {
        format!(" as profile {}", p.bold(&c.active))
    };
    let email = match &c.email {
        Some(e) if e != &c.active => p.dim(&format!(" <{e}>")),
        _ => String::new(),
    };
    info(&format!(
        "logged in{as_profile}{email}{}",
        p.dim(&format!(" — {}", c.expiry_text))
    ));
    if c.active.is_empty() {
        info(&p.dim("tip: attach it to a profile with `wsw save <name>`"));
    }
    warn_env_override(p);
    0
}

fn cmd_logout(paths: &Paths, p: &Palette) -> i32 {
    let out = logout(paths);
    if out.synced_back {
        info(&p.dim(
            "current tokens synced back into the profile — switching back later will not need a new login",
        ));
    }
    if out.ok {
        println!("{} logged out (profiles are kept)", p.green("✔"));
    } else {
        println!("{}", p.yellow("`wrangler logout` failed — run it manually."));
    }
    0
}

fn cmd_rename(paths: &Paths, old_ref: &str, new_name: &str, p: &Palette) -> i32 {
    match rename_profile(paths, old_ref, new_name) {
        Ok(out) => {
            println!(
                "{} renamed profile {} → {}",
                p.green("✔"),
                p.bold(&out.old_name),
                p.bold(&out.new_name)
            );
            0
        }
        Err(e) => die(p, &e),
    }
}

fn cmd_exec(paths: &Paths, reference: &str, cmd_args: &[String], p: &Palette) -> i32 {
    let name = match resolve_profile(paths, reference) {
        Ok(n) => n,
        Err(e) => return die(p, &e),
    };
    println!("{}", p.dim(&format!("→ running with profile \"{name}\"")));
    let outcome = wsw_core::ops::exec_with_profile(paths, &name, cmd_args);
    match (&outcome.restore_error, &outcome.restored_to) {
        (Some(e), _) => {
            println!(
                "{} could not restore the previous login: {}",
                p.yellow("warning:"),
                e
            );
        }
        (None, Some(restored)) => {
            let label = if restored.is_empty() {
                "← restored previous login".to_string()
            } else {
                format!("← restored previous login \"{restored}\"")
            };
            println!("{}", p.dim(&label));
        }
        (None, None) => {}
    }
    if let Some(e) = outcome.run_error {
        return die(p, &e);
    }
    outcome.exit_code
}

fn cmd_refresh(paths: &Paths, reference: Option<&str>, json: bool, p: &Palette) -> i32 {
    let results = match refresh(paths, reference) {
        Ok(r) => r,
        Err(e) => return die(p, &e),
    };
    if results.is_empty() {
        if json {
            println!("{{\"results\":[]}}");
        } else {
            info(&p.dim("no profiles saved yet — `wsw login` first"));
        }
        return 0;
    }
    let failed = results.iter().filter(|r| !r.ok).count();
    if json {
        let report = RefreshReport { results };
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(e) => return die(p, &e.to_string()),
        }
        return if failed > 0 { 1 } else { 0 };
    }
    for r in &results {
        if r.ok {
            let until = r.expires_local();
            let rotated = if r.rotated_refresh_token.unwrap_or(false) {
                p.dim(" (refresh token 已轮换)")
            } else {
                String::new()
            };
            info(&format!(
                "{} {}  token 续期至 {}{}",
                p.green("✔"),
                p.bold(&r.name),
                until,
                rotated
            ));
        } else {
            info(&format!(
                "{} {}  {}",
                p.red("✗"),
                p.bold(&r.name),
                r.error.as_deref().unwrap_or("未知错误")
            ));
        }
    }
    info(&p.dim(&format!(
        "{}/{} refreshed — run regularly (or leave the GUI open) to keep logins fresh",
        results.len() - failed,
        results.len()
    )));
    if failed > 0 { 1 } else { 0 }
}

fn cmd_path(paths: &Paths) -> i32 {
    info(&format!("auth file : {}", paths.auth_file.display()));
    info(&format!("profiles  : {}", paths.profiles_dir.display()));
    info(&format!("active    : {}", paths.active_file.display()));
    0
}

fn help(p: &Palette) -> i32 {
    info(&format!(
        "{} {}",
        p.bold("wrangler-switch"),
        p.dim(&format!(" v{VERSION} — one-click wrangler account switcher"))
    ));
    info("");
    info(&p.bold("Usage:"));
    info("  wsw                     interactive account picker");
    info("  wsw list                list saved profiles (--json for machine output)");
    info("  wsw use <name|#>        switch to a profile (--verify runs whoami)");
    info("  wsw refresh [name]      renew OAuth tokens (all profiles, or one) — no wrangler spawn");
    info("  wsw exec <name> -- <cmd> [args]   run one command as a profile, then restore");
    info("  wsw save [name]         save the current login (profile named by account email)");
    info("  wsw login [name]        `wrangler login`, then save it (named by account email)");
    info("  wsw current             show who is logged in");
    info("  wsw rename <old> <new>  rename a profile");
    info("  wsw delete <name|#>     delete a profile (--yes skips confirm)");
    info("  wsw logout              sync tokens back, then `wrangler logout`");
    info("  wsw path                show file locations");
    info("  wsw help                this help");
    info("");
    info(&p.dim(&format!("auth file: {}", Paths::resolve().auth_file.display())));
    0
}

// ---------------------------------------------------------------------------
// Interactive picker
// ---------------------------------------------------------------------------

fn ask_by_number(title: &str, items: &[String]) -> Option<usize> {
    let body = items
        .iter()
        .enumerate()
        .map(|(i, label)| format!("  {}. {}", i + 1, label))
        .collect::<Vec<_>>()
        .join("\n");
    print!(
        "{title}\n{body}\nSelect 1-{} (q = cancel): ",
        items.len()
    );
    let _ = io::stdout().flush();
    let mut s = String::new();
    if io::stdin().read_line(&mut s).unwrap_or(0) == 0 {
        return None;
    }
    let t = s.trim();
    if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(v) = t.parse::<usize>() {
            if v >= 1 && v <= items.len() {
                return Some(v - 1);
            }
        }
    }
    None
}

/// TTY menu with arrow keys; digits also work as a quick pick.
fn menu_select(p: &Palette, title: &str, items: &[String], initial: usize) -> Option<usize> {
    if !(io::stdout().is_terminal() && io::stdin().is_terminal()) {
        return ask_by_number(title, items);
    }
    use crossterm::cursor::{Hide, MoveTo, Show};
    use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use crossterm::execute;
    use crossterm::queue;
    use crossterm::terminal::{enable_raw_mode, disable_raw_mode, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};

    if items.is_empty() {
        return None;
    }
    if enable_raw_mode().is_err() {
        return ask_by_number(title, items);
    }
    let mut out = io::stdout();
    let _ = execute!(out, EnterAlternateScreen, Hide);
    let mut sel = initial.min(items.len() - 1);
    let mut typed = String::new();
    let picked: Option<usize> = loop {
        let mut lines: Vec<String> = Vec::new();
        let header = format!(
            "{} {}  {}",
            p.cyan("?"),
            p.bold(title),
            p.dim("(↑/↓ move · Enter switch · number · q cancel)")
        );
        lines.push(header);
        lines.push(String::new());
        for (i, label) in items.iter().enumerate() {
            let cur = i == sel;
            let arrow = if cur { p.cyan("❯") } else { " ".to_string() };
            let num = p.dim(&format!("{:>2}", i + 1));
            let text = if cur { p.bold(label) } else { label.clone() };
            lines.push(format!("{arrow} {num} {text}"));
        }
        if !typed.is_empty() {
            lines.push(String::new());
            lines.push(p.dim(&format!("number: {typed}_")));
        }
        let _ = queue!(out, MoveTo(0, 0), Clear(ClearType::All));
        for l in &lines {
            let _ = writeln!(out, "{l}");
        }
        let _ = out.flush();

        let ev = match event::read() {
            Ok(e) => e,
            Err(_) => break None,
        };
        let Event::Key(key) = ev else { continue };
        if key.kind != KeyEventKind::Press && key.kind != KeyEventKind::Repeat {
            continue;
        }
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                finish_menu();
                std::process::exit(130);
            }
            KeyCode::Enter => {
                if !typed.is_empty() {
                    if let Ok(v) = typed.parse::<usize>() {
                        typed.clear();
                        if v >= 1 && v <= items.len() {
                            break Some(v - 1);
                        }
                    }
                }
                break Some(sel);
            }
            KeyCode::Esc => break None,
            KeyCode::Char('q') => break None,
            KeyCode::Up => {
                sel = (sel + items.len() - 1) % items.len();
                typed.clear();
            }
            KeyCode::Down => {
                sel = (sel + 1) % items.len();
                typed.clear();
            }
            KeyCode::Char(c) if c.is_ascii_digit() => {
                typed.push(c);
                if let Ok(v) = typed.parse::<usize>() {
                    if v >= 1 && v <= items.len() && typed.len() >= items.len().to_string().len() {
                        typed.clear();
                        break Some(v - 1);
                    }
                    if v > items.len() {
                        typed.clear();
                    }
                }
            }
            KeyCode::Backspace => {
                typed.pop();
            }
            _ => {}
        }
    };
    finish_menu();

    fn finish_menu() {
        let mut out = io::stdout();
        let _ = execute!(out, Show, LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
    picked
}

fn interactive(paths: &Paths, p: &Palette) -> i32 {
    let data = match list_data(paths) {
        Ok(d) => d,
        Err(e) => return die(p, &e),
    };
    let mut items: Vec<String> = Vec::new();
    let mut kinds: Vec<Option<String>> = Vec::new();
    let mut initial = 0usize;
    for prof in &data.profiles {
        let mark = if Some(prof.name.as_str()) == data.active.as_deref() && data.logged_in {
            p.green("* ")
        } else {
            "  ".to_string()
        };
        let email = match &prof.email {
            Some(e) if !e.is_empty() => p.dim(&format!("{e:<28}")),
            _ => String::new(),
        };
        let (text, ok) = expiry_info(profile_auth(paths, &prof.name).as_ref());
        let expiry = match ok {
            Some(false) => p.red(&text),
            Some(true) => p.green(&text),
            None => p.dim(&text),
        };
        if Some(prof.name.as_str()) == data.active.as_deref() {
            initial = items.len();
        }
        items.push(format!("{mark}{}{}{}", format!("{:<26}", prof.name), email, expiry));
        kinds.push(Some(prof.name.clone()));
    }
    items.push(p.cyan("+ login a new account (wrangler login)"));
    kinds.push(None);

    match menu_select(p, "Switch wrangler account", &items, initial) {
        None => {
            info(&p.dim("cancelled"));
            0
        }
        Some(idx) => match &kinds[idx] {
            Some(name) => cmd_use(paths, name, false, p),
            None => cmd_login(paths, None, p),
        },
    }
}

// ---------------------------------------------------------------------------
// Entry
// ---------------------------------------------------------------------------

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let p = Palette::new();
    let code = run(&argv, &p);
    std::process::exit(code);
}

fn run(argv: &[String], p: &Palette) -> i32 {
    let paths = Paths::resolve();

    // Global info flags: handle before the generic "-flag" filtering below,
    // otherwise "--version" would be stripped and fall through to the picker.
    match argv.first().map(|s| s.as_str()) {
        Some("--version") | Some("-V") | Some("version") => {
            info(VERSION);
            return 0;
        }
        Some("--help") | Some("-h") | Some("help") => return help(p),
        _ => {}
    }

    // exec/run needs the raw tail (it may contain "--" and child flags), so
    // parse it before the generic flag filtering below.
    if matches!(argv.first().map(|s| s.as_str()), Some("exec") | Some("run")) {
        let mut i = 2;
        if argv.get(i).map(|s| s == "--").unwrap_or(false) {
            i += 1;
        }
        let cmd_args: Vec<String> = argv.get(i..).unwrap_or(&[]).to_vec();
        if argv.get(1).is_none() || cmd_args.is_empty() {
            return die(p, "usage: wsw exec <name|#> -- <command> [args...]");
        }
        return cmd_exec(&paths, &argv[1], &cmd_args, p);
    }

    let verify = argv.iter().any(|a| a == "--verify" || a == "-v");
    let yes = argv.iter().any(|a| a == "--yes" || a == "-y");
    let json = argv.iter().any(|a| a == "--json");
    let args: Vec<&String> = argv.iter().filter(|a| !a.starts_with('-')).collect();
    let cmd = args.first().map(|s| s.as_str());
    let rest: Vec<&str> = args.iter().skip(1).map(|s| s.as_str()).collect();

    match cmd {
        None => interactive(&paths, p),
        Some("list") | Some("ls") => {
            if json {
                cmd_list_json(&paths, p)
            } else {
                cmd_list(&paths, p)
            }
        }
        Some("use") | Some("switch") => match rest.first() {
            Some(r) => cmd_use(&paths, r, verify, p),
            None => die(p, "usage: wsw use <name|#>"),
        },
        Some("save") | Some("add") => cmd_save(&paths, rest.first().map(|s| s.to_string()), p),
        Some("login") => cmd_login(&paths, rest.first().map(|s| s.to_string()), p),
        Some("rename") | Some("mv") => {
            if rest.len() < 2 {
                die(p, "usage: wsw rename <old-name> <new-name>")
            } else {
                cmd_rename(&paths, rest[0], rest[1], p)
            }
        }
        Some("delete") | Some("rm") => match rest.first() {
            Some(r) => cmd_delete(&paths, r, yes, p),
            None => die(p, "usage: wsw delete <name|#>"),
        },
        Some("current") | Some("who") => cmd_current(&paths, p),
        Some("refresh") | Some("renew") => cmd_refresh(&paths, rest.first().copied(), json, p),
        Some("logout") => cmd_logout(&paths, p),
        Some("path") => cmd_path(&paths),
        Some("help") | Some("--help") | Some("-h") => help(p),
        Some("version") | Some("--version") => {
            info(VERSION);
            0
        }
        Some(other) => die(p, &format!("unknown command \"{other}\" — try `wsw help`")),
    }
}
