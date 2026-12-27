//! Spawning wrangler (and user commands) portably. On Windows the npm
//! shims are `.cmd` files that only run through `cmd /C`, so wrangler is
//! always invoked through the command processor there.

use crate::util::parse_whoami_email;
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn is_windows() -> bool {
    cfg!(windows)
}

#[cfg(windows)]
fn hide_console(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_cmd: &mut Command) {}

/// Build a command that runs `wrangler <args>`.
pub fn wrangler_command(args: &[&str]) -> Command {
    let mut cmd = if is_windows() {
        let mut c = Command::new("cmd");
        c.arg("/C").arg("wrangler");
        c
    } else {
        Command::new("wrangler")
    };
    cmd.args(args);
    cmd
}

/// Run `wrangler <args>` attached to the current terminal.
pub fn run_wrangler(args: &[&str]) -> Result<i32, String> {
    let mut cmd = wrangler_command(args);
    let status = cmd.status().map_err(|e| format!("failed to run wrangler: {e}"))?;
    Ok(status.code().unwrap_or(1))
}

/// Run wrangler silently, capturing stdout+stderr, with a hard timeout.
pub fn capture_wrangler(args: &[&str], timeout: Duration) -> Option<Captured> {
    let mut cmd = wrangler_command(args);
    cmd.env("WRANGLER_SEND_METRICS", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut cmd);
    run_captured(cmd, timeout)
}

pub struct Captured {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Captured {
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_string()
    }
    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_string()
    }
}

fn drain<R: Read + Send + 'static>(mut r: R) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = r.read_to_end(&mut buf);
        buf
    })
}

fn run_captured(mut cmd: Command, timeout: Duration) -> Option<Captured> {
    let mut child = cmd.spawn().ok()?;
    let out_thread = child.stdout.take().map(drain);
    let err_thread = child.stderr.take().map(drain);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let stdout = out_thread.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = err_thread.and_then(|h| h.join().ok()).unwrap_or_default();
    Some(Captured {
        code: status.code(),
        stdout,
        stderr,
    })
}

/// Best-effort e-mail lookup for the current wrangler login.
/// `wrangler whoami` cold start + API round-trip easily takes 20s+, so the
/// timeout is generous (60s) and failure just yields `None`.
pub fn capture_whoami_email() -> Option<String> {
    if std::env::var("WSW_SKIP_WHOAMI").map(|v| !v.is_empty()).unwrap_or(false) {
        return None;
    }
    let out = capture_wrangler(&["whoami"], Duration::from_secs(60))?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    parse_whoami_email(&text)
}

/// Run an arbitrary command with inherited stdio and return its exit code.
/// On Windows `.cmd`/`.bat` shims go through `cmd /C`; real executables are
/// spawned directly so their argv survives untouched.
pub fn spawn_inherit(args: &[String]) -> Result<i32, String> {
    if args.is_empty() {
        return Err("empty command".into());
    }
    let program = &args[0];
    let mut cmd = if is_windows() {
        let lower = program.to_ascii_lowercase();
        let is_shim = lower.ends_with(".cmd")
            || lower.ends_with(".bat")
            || (!lower.contains('.'));
        if is_shim {
            let mut c = Command::new("cmd");
            c.arg("/C").arg(program);
            c
        } else {
            Command::new(program)
        }
    } else {
        Command::new(program)
    };
    cmd.args(&args[1..]);
    let status = cmd.status().map_err(|e| format!("failed to run {}: {e}", serde_json::to_string(program).unwrap_or_default()))?;
    Ok(status.code().unwrap_or(1))
}
