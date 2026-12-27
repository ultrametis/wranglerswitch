//! End-to-end CLI tests. Every test runs against a throwaway
//! XDG_CONFIG_HOME sandbox, so real wrangler credentials are never touched.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

fn auth_body(access: &str, refresh: &str) -> String {
    format!(
        "oauth_token = \"{access}\"\nrefresh_token = \"{refresh}\"\nexpiration_time = \"2026-01-01T00:00:00.000Z\"\nscopes = [ \"account:read\" ]\n"
    )
}

struct Sandbox {
    dir: PathBuf,
    profiles: PathBuf,
    auth_file: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "wsw-test-{}-{}",
            std::process::id(),
            unique_id()
        ));
        let wrangler = dir.join(".wrangler");
        fs::create_dir_all(wrangler.join("config")).unwrap();
        fs::create_dir_all(wrangler.join("profiles")).unwrap();
        Sandbox {
            auth_file: wrangler.join("config").join("default.toml"),
            profiles: wrangler.join("profiles"),
            dir,
        }
    }
    fn write_auth(&self) {
        self.write_auth_tokens("access-1", "refresh-1");
    }
    fn write_auth_tokens(&self, access: &str, refresh: &str) {
        fs::write(&self.auth_file, auth_body(access, refresh)).unwrap();
    }
    fn write_profile(&self, name: &str, body: &str) {
        fs::write(self.profiles.join(format!("{name}.toml")), body).unwrap();
    }
    fn run(&self, args: &[&str], extra_env: &[(&str, &str)]) -> (i32, String, String) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_wsw"));
        cmd.args(args)
            .env("XDG_CONFIG_HOME", &self.dir)
            .env("WSW_SKIP_WHOAMI", "1")
            .env_remove("CLOUDFLARE_API_TOKEN")
            .env_remove("WRANGLER_TOKEN_URL")
            .env_remove("WRANGLER_CLIENT_ID");
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("failed to run wsw");
        (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn unique_id() -> u128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
}

// ---------------------------------------------------------------------------
// Minimal fake OAuth token endpoint
// ---------------------------------------------------------------------------

struct Request {
    #[allow(dead_code)]
    method: String,
    #[allow(dead_code)]
    path: String,
    params: HashMap<String, String>,
}

struct FakeServer {
    url: String,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
    hits: Arc<AtomicUsize>,
}

impl FakeServer {
    fn start<F>(handler: F) -> Self
    where
        F: Fn(&Request) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicUsize::new(0));
        let handler = Arc::new(handler);
        let stop2 = stop.clone();
        let hits2 = hits.clone();
        let join = thread::spawn(move || {
            while !stop2.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let handler = handler.clone();
                        let hits = hits2.clone();
                        // Handle on the same thread: the CLI issues one
                        // refresh request at a time and waits for the reply.
                        handle_conn(stream, handler.as_ref(), &hits);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        FakeServer {
            url: format!("http://127.0.0.1:{port}/oauth2/token"),
            stop,
            join: Some(join),
            hits,
        }
    }
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn handle_conn<F>(mut stream: TcpStream, handler: &F, hits: &AtomicUsize)
where
    F: Fn(&Request) -> (u16, String),
{
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }
    while buf.len() < header_end + content_length {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(_) => break,
        }
    }
    let body = String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + content_length)]).to_string();
    let mut params = HashMap::new();
    for pair in body.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        params.insert(url_decode(k), url_decode(v));
    }
    hits.fetch_add(1, Ordering::SeqCst);
    let req = Request { method, path, params };
    let (status, resp_body) = handler(&req);
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        500 => "Internal Server Error",
        _ => "Status",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// Tiny JSON helpers (serde_json is a dev-dependency of the CLI crate)
// ---------------------------------------------------------------------------

use serde_json::Value;

fn parse_json(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|e| panic!("invalid JSON ({e}): {s}"))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn list_json_on_empty_sandbox() {
    let s = Sandbox::new();
    let (code, stdout, stderr) = s.run(&["list", "--json"], &[]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        parse_json(&stdout),
        serde_json::json!({"active": null, "loggedIn": false, "profiles": []})
    );
}

#[test]
fn save_list_rename_use_current_delete_roundtrip() {
    let s = Sandbox::new();
    s.write_auth();
    assert_eq!(s.run(&["save", "me@example.com"], &[]).0, 0);

    let data = parse_json(&s.run(&["list", "--json"], &[]).1);
    assert_eq!(data["active"], "me@example.com");
    assert_eq!(data["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(data["profiles"][0]["name"], "me@example.com");

    assert_eq!(s.run(&["rename", "me@example.com", "other@example.com"], &[]).0, 0);
    let renamed = parse_json(&s.run(&["list", "--json"], &[]).1);
    assert_eq!(renamed["active"], "other@example.com");
    assert_eq!(renamed["profiles"][0]["name"], "other@example.com");

    assert_eq!(s.run(&["use", "1"], &[]).0, 0);
    let (_, cur, _) = s.run(&["current"], &[]);
    assert!(cur.contains("other@example.com"), "{cur}");

    let (dcode, dout, _) = s.run(&["delete", "other@example.com", "-y"], &[]);
    assert_eq!(dcode, 0);
    assert!(dout.contains("no longer"), "{dout}");
    let data = parse_json(&s.run(&["list", "--json"], &[]).1);
    assert!(data["profiles"].as_array().unwrap().is_empty());
    assert_eq!(data["active"], Value::Null);
}

#[test]
fn refresh_renews_tokens_in_place_rotates_refresh_token_and_keeps_bak() {
    let server = FakeServer::start(|req| {
        assert_eq!(req.params.get("grant_type").map(String::as_str), Some("refresh_token"));
        assert_eq!(
            req.params.get("client_id").map(String::as_str),
            Some("54d11594-84e4-41aa-b438-e81b8fa78ee7")
        );
        (
            200,
            serde_json::json!({
                "access_token": "ACCESS-2",
                "refresh_token": "REFRESH-2",
                "expires_in": 3600,
                "scope": "account:read user:read"
            })
            .to_string(),
        )
    });
    let s = Sandbox::new();
    s.write_auth();
    s.run(&["save", "a@example.com"], &[]);

    let (code, stdout, stderr) = s.run(&["refresh", "--json"], &[("WRANGLER_TOKEN_URL", &server.url)]);
    assert_eq!(code, 0, "{stderr}");
    let data = parse_json(&stdout);
    assert_eq!(data["results"][0]["ok"], true);
    assert_eq!(data["results"][0]["rotatedRefreshToken"], true);
    // The GUI patches card expiry in place from this field.
    assert_eq!(data["results"][0]["expiresInHours"], 1);

    let profile = fs::read_to_string(s.profiles.join("a@example.com.toml")).unwrap();
    assert!(profile.contains("ACCESS-2"), "{profile}");
    assert!(profile.contains("REFRESH-2"), "{profile}");
    assert!(profile.contains("user:read"), "{profile}");
    let live = fs::read_to_string(&s.auth_file).unwrap();
    assert!(live.contains("REFRESH-2"), "{live}");
    assert!(s.profiles.join("a@example.com.toml.bak").exists());
}

#[test]
fn refresh_reports_per_account_failures_in_json_even_when_exit_is_1() {
    let server = FakeServer::start(|req| {
        if req.params.get("refresh_token").map(String::as_str) == Some("revoked") {
            return (
                400,
                serde_json::json!({"error": "invalid_grant", "error_description": "revoked"}).to_string(),
            );
        }
        (200, serde_json::json!({"access_token": "NEW", "expires_in": 3600}).to_string())
    });
    let s = Sandbox::new();
    s.write_auth_tokens("good-access", "good-refresh");
    s.run(&["save", "good@example.com"], &[]);
    s.write_profile("dead@example.com", &auth_body("old", "revoked"));

    let (code, stdout, _) = s.run(&["refresh", "--json"], &[("WRANGLER_TOKEN_URL", &server.url)]);
    assert_eq!(code, 1);
    let data = parse_json(&stdout);
    let results = data["results"].as_array().unwrap();
    let good = results.iter().find(|x| x["name"] == "good@example.com").unwrap();
    let dead = results.iter().find(|x| x["name"] == "dead@example.com").unwrap();
    assert_eq!(good["ok"], true);
    assert_eq!(dead["ok"], false);
    assert!(dead["error"].as_str().unwrap().contains("invalid_grant"), "{dead}");
    // Only a permanent rejection marks the profile; transient failures don't.
    assert_eq!(dead["needsLogin"], true);
    assert_eq!(good["needsLogin"], false);

    // The flag is persisted in meta.json and surfaced by `list --json`.
    let list = parse_json(&s.run(&["list", "--json"], &[]).1);
    let profs = list["profiles"].as_array().unwrap();
    let dead_row = profs.iter().find(|p| p["name"] == "dead@example.com").unwrap();
    let good_row = profs.iter().find(|p| p["name"] == "good@example.com").unwrap();
    assert_eq!(dead_row["needsLogin"], true);
    assert_eq!(good_row["needsLogin"], false);

    // Switching still swaps the file, but says up front that wrangler will
    // reject the credential instead of printing a bare success.
    let (ucode, uout, _) = s.run(&["use", "dead@example.com"], &[]);
    assert_eq!(ucode, 0);
    assert!(uout.contains("refresh token was rejected"), "{uout}");

    // Saving a fresh login over the profile repairs it.
    s.write_auth_tokens("fresh-access", "fresh-refresh");
    assert_eq!(s.run(&["save", "dead@example.com"], &[]).0, 0);
    let repaired = parse_json(&s.run(&["list", "--json"], &[]).1);
    let dead_row = repaired["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "dead@example.com")
        .unwrap();
    assert_eq!(dead_row["needsLogin"], false);
}

#[test]
fn server_errors_are_transient_and_do_not_demand_relogin() {
    let server = FakeServer::start(|_| (500, serde_json::json!({"error": "internal_error"}).to_string()));
    let s = Sandbox::new();
    s.write_auth();
    s.run(&["save", "flaky@example.com"], &[]);

    let (code, stdout, _) = s.run(&["refresh", "--json"], &[("WRANGLER_TOKEN_URL", &server.url)]);
    assert_eq!(code, 1);
    let data = parse_json(&stdout);
    assert_eq!(data["results"][0]["ok"], false);
    assert_eq!(data["results"][0]["needsLogin"], false);

    let list = parse_json(&s.run(&["list", "--json"], &[]).1);
    assert_eq!(list["profiles"][0]["needsLogin"], false);
}

#[test]
fn refresh_validates_required_fields_before_calling_endpoint() {
    let server = FakeServer::start(|_| (200, serde_json::json!({"access_token": "X", "expires_in": 3600}).to_string()));
    let s = Sandbox::new();
    s.write_profile("broken@example.com", "oauth_token = \"a\"\nrefresh_token = \"b\"\n");

    let (code, stdout, _) = s.run(&["refresh", "--json"], &[("WRANGLER_TOKEN_URL", &server.url)]);
    assert_eq!(code, 1);
    let data = parse_json(&stdout);
    assert_eq!(data["results"][0]["ok"], false);
    let err = data["results"][0]["error"].as_str().unwrap();
    assert!(err.contains("expiration_time"), "{err}");
    assert_eq!(server.hits(), 0, "endpoint must not rotate tokens we cannot persist");
}

/// Writes a tiny inspector script used by the exec test.
fn write_inspector(dir: &Path) -> PathBuf {
    let path = dir.join("inspect.mjs");
    let script = r#"
import fs from 'node:fs';
import path from 'node:path';
const p = path.join(process.env.XDG_CONFIG_HOME, '.wrangler', 'config', 'default.toml');
console.log('ARGS=' + process.argv.slice(2).join('|'));
console.log('TOKEN=' + (fs.readFileSync(p, 'utf8').match(/oauth_token = "([^"]+)"/) || [])[1]);
"#;
    fs::write(&path, script).unwrap();
    path
}

#[test]
fn exec_runs_with_target_profile_forwards_spaced_args_then_restores() {
    let s = Sandbox::new();
    s.write_auth_tokens("original", "r1");
    s.write_profile("other@example.com", &auth_body("other", "r2"));
    let inspector = write_inspector(&s.dir);

    let node = which_node().expect("node required for exec test");
    let (code, stdout, stderr) = s.run(
        &[
            "exec",
            "other@example.com",
            "--",
            node.to_str().unwrap(),
            inspector.to_str().unwrap(),
            "hello world",
            "a&b",
        ],
        &[],
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("ARGS=hello world|a&b"), "{stdout}");
    assert!(stdout.contains("TOKEN=other"), "{stdout}");
    assert!(fs::read_to_string(&s.auth_file).unwrap().contains("original"));
}

fn which_node() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "node.exe" } else { "node" };
    if let Ok(out) = Command::new(exe).arg("--version").output() {
        if out.status.success() {
            return Some(PathBuf::from(exe));
        }
    }
    // Fall back to searching PATH directories for the executable.
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join(exe);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

#[test]
fn versions_stay_in_sync() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let gui = fs::read_to_string(root.join("gui").join("Cargo.toml")).unwrap();
    let workspace = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let ws_version = workspace
        .lines()
        .find_map(|l| l.strip_prefix("version = ").map(|v| v.trim_matches('"').to_string()))
        .expect("workspace version");
    assert_eq!(ws_version, env!("CARGO_PKG_VERSION"));
    // gui/Cargo.toml inherits the workspace version, so both binaries move together.
    assert!(
        gui.contains("version.workspace = true"),
        "gui/Cargo.toml should inherit the workspace version"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_wsw")).arg("--version").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), ws_version);
}
