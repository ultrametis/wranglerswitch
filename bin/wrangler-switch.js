#!/usr/bin/env node
'use strict';

/*
 * wrangler-switch — one-click switcher for multiple wrangler (Cloudflare) logins.
 *
 * How it works: wrangler stores OAuth credentials in a single file
 * (config/default.toml inside the wrangler config dir). This tool keeps a
 * named copy of that file per account ("profile") and swaps it into place.
 * Before switching away it writes the live file back into the outgoing
 * profile, so refresh tokens rotated by wrangler are never lost.
 */

const fs = require('fs');
const os = require('os');
const path = require('path');
const readline = require('readline');
const { spawnSync } = require('child_process');

const VERSION = '1.3.1';

// ---------------------------------------------------------------------------
// Paths (mirrors wrangler's xdg-app-paths resolution)
// ---------------------------------------------------------------------------

function resolveWranglerDir() {
  if (process.env.XDG_CONFIG_HOME) {
    return path.join(process.env.XDG_CONFIG_HOME, '.wrangler');
  }
  if (process.platform === 'win32') {
    const appData =
      process.env.APPDATA || path.join(os.homedir(), 'AppData', 'Roaming');
    return path.join(appData, 'xdg.config', '.wrangler');
  }
  return path.join(os.homedir(), '.config', '.wrangler');
}

const WRANGLER_DIR = resolveWranglerDir();
const CONFIG_DIR = path.join(WRANGLER_DIR, 'config');
const AUTH_FILE = path.join(CONFIG_DIR, 'default.toml');
const PROFILES_DIR = path.join(WRANGLER_DIR, 'profiles');
const ACTIVE_FILE = path.join(WRANGLER_DIR, 'active-profile');
const META_FILE = path.join(PROFILES_DIR, 'meta.json');

// ---------------------------------------------------------------------------
// Small utils
// ---------------------------------------------------------------------------

const isTTY = process.stdout.isTTY;
const c = {
  cyan: (s) => (isTTY ? `\x1b[36m${s}\x1b[0m` : s),
  green: (s) => (isTTY ? `\x1b[32m${s}\x1b[0m` : s),
  yellow: (s) => (isTTY ? `\x1b[33m${s}\x1b[0m` : s),
  red: (s) => (isTTY ? `\x1b[31m${s}\x1b[0m` : s),
  dim: (s) => (isTTY ? `\x1b[2m${s}\x1b[0m` : s),
  bold: (s) => (isTTY ? `\x1b[1m${s}\x1b[0m` : s),
};

function die(msg, code = 1) {
  console.error(c.red('error:') + ' ' + msg);
  process.exit(code);
}

function info(msg) {
  console.log(msg);
}

function warnEnvOverride() {
  if (process.env.CLOUDFLARE_API_TOKEN) {
    console.log(
      c.yellow('warning:') +
        ' CLOUDFLARE_API_TOKEN is set in your environment — wrangler will ' +
        'use it and ignore the OAuth login entirely.'
    );
  }
}

function validateName(name) {
  // "@" and "+" are allowed so an e-mail address can be used directly as a name
  if (!/^[A-Za-z0-9][A-Za-z0-9._@+-]*$/.test(name) || name.length > 100) {
    die(
      `invalid profile name ${JSON.stringify(name)} — use letters, digits, ".", "_", "-", "@" or "+"`
    );
  }
  return name;
}

// ---------------------------------------------------------------------------
// Auth file / profile store
// ---------------------------------------------------------------------------

function readText(file) {
  try {
    return fs.readFileSync(file, 'utf8');
  } catch {
    return null;
  }
}

// Light-weight TOML field extraction — enough for display, copying is verbatim.
function parseAuth(text) {
  if (!text) return null;
  const grab = (key) => {
    const m = text.match(new RegExp(`^${key}\\s*=\\s*"([^"]*)"`, 'm'));
    return m ? m[1] : null;
  };
  const scopes = (() => {
    const m = text.match(/^scopes\s*=\s*\[([^\]]*)\]/m);
    return m ? m[1].split(',').filter((s) => s.trim()).length : 0;
  })();
  return {
    oauthToken: grab('oauth_token'),
    refreshToken: grab('refresh_token'),
    expirationTime: grab('expiration_time'),
    scopes,
  };
}

function liveAuth() {
  const text = readText(AUTH_FILE);
  if (text === null) return null;
  const parsed = parseAuth(text);
  return parsed && parsed.oauthToken ? parsed : null;
}

function listProfiles() {
  try {
    return fs
      .readdirSync(PROFILES_DIR)
      .filter((f) => f.endsWith('.toml'))
      .map((f) => f.slice(0, -5))
      .sort();
  } catch {
    return [];
  }
}

function profileFile(name) {
  return path.join(PROFILES_DIR, `${name}.toml`);
}

function profileAuth(name) {
  return parseAuth(readText(profileFile(name)));
}

function readActive() {
  const name = (readText(ACTIVE_FILE) || '').trim();
  return name && listProfiles().includes(name) ? name : '';
}

function writeActive(name) {
  fs.mkdirSync(path.dirname(ACTIVE_FILE), { recursive: true });
  fs.writeFileSync(ACTIVE_FILE, name || '', 'utf8');
}

function expiryInfo(auth) {
  if (!auth || !auth.expirationTime) return { text: 'unknown expiry', ok: null };
  const d = new Date(auth.expirationTime);
  if (Number.isNaN(d.getTime())) return { text: auth.expirationTime, ok: null };
  const ok = d.getTime() > Date.now();
  const text = `expires ${d.toLocaleString()}`;
  return { text: ok ? text : `${text} (expired)`, ok };
}

function tokenHint(auth) {
  if (!auth || !auth.oauthToken) return '';
  return c.dim(`token ${auth.oauthToken.slice(0, 6)}…`);
}

// ---------------------------------------------------------------------------
// Profile metadata (email of the logged-in user, capture time)
// ---------------------------------------------------------------------------

function readMeta() {
  try {
    return JSON.parse(fs.readFileSync(META_FILE, 'utf8')) || {};
  } catch {
    return {};
  }
}

function writeMeta(meta) {
  fs.mkdirSync(PROFILES_DIR, { recursive: true });
  fs.writeFileSync(META_FILE, JSON.stringify(meta, null, 2) + '\n', 'utf8');
}

function setProfileMeta(name, patch) {
  const meta = readMeta();
  meta[name] = Object.assign({}, meta[name], patch);
  writeMeta(meta);
}

// `needsLogin` records a refresh failure that only a fresh `wrangler login`
// can repair (the token endpoint rejected the refresh token). Transient
// failures — network down, token endpoint unreachable — are NOT recorded, so
// a flaky connection never nags the user to re-login.
function markNeedsLogin(name, code) {
  setProfileMeta(name, {
    needsLogin: true,
    refreshError: code,
    refreshErrorAt: new Date().toISOString(),
  });
}

function clearNeedsLogin(name) {
  const meta = readMeta();
  const entry = meta[name];
  if (
    !entry ||
    !('needsLogin' in entry || 'refreshError' in entry || 'refreshErrorAt' in entry)
  ) {
    return;
  }
  delete entry.needsLogin;
  delete entry.refreshError;
  delete entry.refreshErrorAt;
  writeMeta(meta);
}

function needsLogin(name) {
  return Boolean((readMeta()[name] || {}).needsLogin);
}

// An error that re-running refresh cannot fix: the stored credentials
// themselves are unusable, so the user has to log in again.
function unusableCredentials(message) {
  const e = new Error(message);
  e.unusable = true;
  return e;
}

function emailOf(name) {
  return (readMeta()[name] || {}).email || null;
}

function emailLabel(name) {
  const e = emailOf(name);
  return e && e !== name ? c.dim(e) : '';
}

// Best-effort: ask wrangler who the current OAuth user is, to label profiles.
// NOTE: wrangler cold start + Cloudflare API round-trip can easily take 20s+,
// so the timeout must be generous or detection will always "fail".
function captureWhoamiEmail() {
  if (process.env.WSW_SKIP_WHOAMI) return null;
  try {
    const r = spawnCmd(['wrangler', 'whoami'], {
      encoding: 'utf8',
      timeout: 60000,
      stdio: ['ignore', 'pipe', 'pipe'],
      env: Object.assign({}, process.env, { WRANGLER_SEND_METRICS: 'false' }),
    });
    const text = `${r.stdout || ''}\n${r.stderr || ''}`.replace(
      /\x1b\[[0-9;?]*[A-Za-z]/g,
      ''
    );
    const m1 = text.match(
      /associated with the email\s+[`'"]?([^\s`'"]+@[^\s`'"]+)/i
    );
    if (m1) return m1[1].replace(/[.,;:!?)]+$/, '');
    const m2 = text.match(/[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/);
    return m2 ? m2[0] : null;
  } catch {
    return null;
  }
}

// Write the live credential file back into the active profile so that
// refresh-token rotations performed by wrangler are preserved.
function syncBackActiveProfile() {
  const active = readActive();
  if (!active) return false;
  const live = readText(AUTH_FILE);
  if (live === null) return false;
  const stored = readText(profileFile(active));
  if (stored === live) return false;
  fs.writeFileSync(profileFile(active), live, 'utf8');
  return true;
}

function genProfileName() {
  const taken = new Set(listProfiles());
  let n = taken.size + 1;
  while (taken.has(`account-${n}`)) n++;
  return `account-${n}`;
}

// ---------------------------------------------------------------------------
// wrangler subprocess
// ---------------------------------------------------------------------------

// Run an external command. On Windows the npm shims are .cmd files, which can
// only be spawned through a shell, so the argv is re-assembled into one command
// line — every argument must therefore be quoted for cmd.exe, or arguments
// containing spaces ("wrangler deploy --message 'fix bug'") get split again.
// All call sites pass tool-controlled values except exec, which forwards the
// user's own command line (the user could run it directly anyway).
function winQuoteArg(arg) {
  const s = String(arg);
  if (s !== '' && !/[\s"&|<>^()]/.test(s)) return s;
  // CRT quoting rules: cmd.exe forwards the token verbatim once quoted, and
  // backslash runs before a quote must be doubled (with the quote escaped).
  let out = '"';
  let backslashes = 0;
  for (const ch of s) {
    if (ch === '\\') {
      backslashes++;
      continue;
    }
    if (ch === '"') {
      out += '\\'.repeat(backslashes * 2 + 1) + '"';
    } else {
      out += '\\'.repeat(backslashes) + ch;
    }
    backslashes = 0;
  }
  return out + '\\'.repeat(backslashes * 2) + '"';
}

function spawnCmd(cmdArgs, opts) {
  if (process.platform === 'win32') {
    const line = cmdArgs.map(winQuoteArg).join(' ');
    return spawnSync(line, Object.assign({ shell: true }, opts));
  }
  return spawnSync(cmdArgs[0], cmdArgs.slice(1), opts);
}

function runWrangler(args) {
  return spawnCmd(['wrangler', ...args], { stdio: 'inherit' });
}

function whoami() {
  const r = runWrangler(['whoami']);
  if (r.status !== 0) {
    console.log(c.yellow('`wrangler whoami` failed — the switch itself is done.'));
  }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

function cmdListJson() {
  const active = readActive();
  const meta = readMeta();
  const profiles = listProfiles().map((name) => {
    const auth = profileAuth(name);
    const exp = auth && auth.expirationTime;
    const expMs = exp ? new Date(exp).getTime() : null;
    const m = meta[name] || {};
    return {
      name,
      email: m.email || null,
      expirationTime: exp,
      expired: expMs === null ? null : expMs < Date.now(),
      expiresInHours: expMs === null ? null : Math.round((expMs - Date.now()) / 3600000),
      // The refresh token was refused: switching to this profile cannot log
      // in until `wsw login <name>` runs again.
      needsLogin: Boolean(m.needsLogin),
      savedAt: m.savedAt || null,
    };
  });
  console.log(
    JSON.stringify({ active: active || null, loggedIn: Boolean(liveAuth()), profiles }, null, 2)
  );
}

function cmdList() {
  const active = readActive();
  const live = liveAuth();
  const meta = readMeta();
  const profiles = listProfiles();
  info(c.bold(`Profiles (${profiles.length}) — ${PROFILES_DIR}`));
  if (profiles.length === 0) {
    info(c.dim('  (none yet)'));
    info('');
    info('Create one from the current login: ' + c.cyan('wsw save <name>'));
    info('Or log in a new account:        ' + c.cyan('wsw login <name>'));
  }
  for (const name of profiles) {
    const mark = name === active && live ? c.green('*') : ' ';
    const auth = profileAuth(name);
    const { text, ok } = expiryInfo(auth);
    const expiry = (meta[name] || {}).needsLogin
      ? c.red('re-login required')
      : ok === false
      ? c.red(text)
      : ok
      ? c.green(text)
      : c.dim(text);
    const email = emailLabel(name);
    info(
      `  ${mark} ${c.bold(name.padEnd(28))}` +
        (email ? ` ${email.padEnd(28)}` : '') +
        ` ${expiry}  ${tokenHint(auth)}`
    );
  }
  info('');
  info(
    (live ? 'logged in' : c.yellow('not logged in')) +
      (active ? c.dim(` as profile "${active}"`) : '')
  );
  if (Object.values(meta).some((m) => m && m.needsLogin)) {
    info(
      c.dim(
        're-login required profiles have a rejected refresh token — repair with `wsw login <name>`'
      )
    );
  }
}

function resolveProfile(ref) {
  const profiles = listProfiles();
  if (/^\d+$/.test(ref)) {
    const i = Number(ref) - 1;
    if (i < 0 || i >= profiles.length) die(`no profile number ${ref}`);
    return profiles[i];
  }
  if (!profiles.includes(ref)) {
    die(`no profile "${ref}". Saved: ${profiles.join(', ') || '(none)'}`);
  }
  return ref;
}

function cmdUse(ref, { verify = false } = {}) {
  const name = resolveProfile(ref);
  const before = readText(AUTH_FILE);
  const wasActive = readActive();

  if (syncBackActiveProfile()) {
    info(c.dim('refreshed tokens of the previous profile saved back'));
  }

  fs.mkdirSync(CONFIG_DIR, { recursive: true });
  fs.copyFileSync(profileFile(name), AUTH_FILE);
  writeActive(name);

  if (before === readText(AUTH_FILE) && wasActive === name) {
    info(c.dim(`already on profile "${name}" — nothing to do`));
    return;
  }
  const { text, ok } = expiryInfo(profileAuth(name));
  const email = emailOf(name);
  console.log(
    c.green('✔') +
      ` switched to ` +
      c.bold(name) +
      (email && email !== name ? c.dim(` <${email}>`) : '') +
      c.dim(` (${text})`)
  );
  // The credential file is now in place, but wrangler will refuse to use it:
  // say so up front instead of leaving the user with a silent "not logged in".
  if (needsLogin(name)) {
    console.log(
      c.yellow('warning:') +
        ` this profile's refresh token was rejected — wrangler will report "Not logged in".` +
        ` Re-login with: ` +
        c.cyan(`wsw login ${name}`)
    );
  }
  warnEnvOverride();
  if (verify) {
    console.log(c.dim('--- wrangler whoami ---'));
    whoami();
  } else {
    console.log(c.dim('confirm with: wrangler whoami'));
  }
}

function saveCurrentAs(name, knownEmail) {
  validateName(name);
  if (!liveAuth()) {
    die(
      'not logged in — run `wsw login` first (or `wrangler login`, then `wsw save`)'
    );
  }
  const existed = fs.existsSync(profileFile(name));
  fs.mkdirSync(PROFILES_DIR, { recursive: true });
  fs.copyFileSync(AUTH_FILE, profileFile(name));
  const email = knownEmail || (name.includes('@') ? name : captureWhoamiEmail());
  const patch = { savedAt: new Date().toISOString() };
  if (email) patch.email = email;
  setProfileMeta(name, patch);
  // A fresh save (or the save at the end of `wsw login`) replaces whatever
  // the token endpoint previously rejected.
  clearNeedsLogin(name);
  writeActive(name);
  console.log(
    c.green('✔') +
      ` ${existed ? 'updated' : 'saved current login as'} profile ` +
      c.bold(name) +
      (email && email !== name ? c.dim(` <${email}>`) : '')
  );
}

async function cmdSave(name) {
  if (!name) {
    console.log(
      c.dim('detecting the account via `wrangler whoami` (may take a while) …')
    );
    name = captureWhoamiEmail() || '';
    if (!name) {
      name = await ask(
        'could not detect the account email (`wrangler whoami` timed out or failed) — name this profile manually: ',
        genProfileName()
      );
    }
  }
  saveCurrentAs(name);
}

async function cmdLogin(name) {
  console.log(
    c.dim(
      'starting `wrangler login` — complete it in the browser; the profile is named after the account automatically'
    )
  );
  const r = runWrangler(['login']);
  if (r.status !== 0 || r.error) {
    die('`wrangler login` did not complete — nothing saved');
  }
  if (!liveAuth()) {
    die('`wrangler login` reported success but no credentials were written');
  }
  if (!name) {
    console.log(
      c.dim('identifying the account via `wrangler whoami` (may take a while) …')
    );
    name = captureWhoamiEmail() || '';
    if (name) {
      console.log(c.dim(`account detected: ${name}`));
    } else {
      name = await ask(
        'could not detect the account email (`wrangler whoami` timed out or failed) — name this profile manually: ',
        genProfileName()
      );
    }
  }
  saveCurrentAs(name);
}

async function cmdDelete(ref, { yes = false } = {}) {
  const name = resolveProfile(ref);
  if (!yes) {
    const answer = await ask(`Delete profile "${name}"? [y/N] `, '');
    if (!/^(y|yes)$/i.test(answer)) {
      info(c.dim('cancelled'));
      return;
    }
  }
  const wasActive = readActive(); // read before the delete invalidates name
  fs.rmSync(profileFile(name));
  const meta = readMeta();
  if (meta[name]) {
    delete meta[name];
    writeMeta(meta);
  }
  if (wasActive === name) writeActive('');
  console.log(c.green('✔') + ` deleted profile ` + c.bold(name));
  if (wasActive === name && liveAuth()) {
    console.log(
      c.yellow('note:') +
        ' wrangler is still logged in with this account — its rotated tokens are no longer' +
        ' saved anywhere. Run `wsw save <name>` to keep it, or `wsw logout` to sign out.'
    );
  }
}

function cmdCurrent() {
  const active = readActive();
  const live = liveAuth();
  if (!live) {
    info('not logged in' + (active ? c.dim(` (profile "${active}" has no live session)`) : ''));
    warnEnvOverride();
    return;
  }
  const { text } = expiryInfo(live);
  const email = active ? emailOf(active) : null;
  info(
    `logged in` +
      (active ? ` as profile ` + c.bold(active) : c.dim(' (not tracked to a profile)')) +
      (email && email !== active ? c.dim(` <${email}>`) : '') +
      c.dim(` — ${text}`)
  );
  if (!active) {
    info(c.dim('tip: attach it to a profile with `wsw save <name>`'));
  }
  warnEnvOverride();
}

function cmdLogout() {
  const synced = syncBackActiveProfile();
  if (synced) {
    info(c.dim('current tokens synced back into the profile — switching back later will not need a new login'));
  }
  const r = runWrangler(['logout']);
  writeActive('');
  if (r.status !== 0) {
    console.log(c.yellow('`wrangler logout` failed — run it manually.'));
  } else {
    console.log(c.green('✔') + ' logged out (profiles are kept)');
  }
}

function cmdRename(oldRef, newName) {
  const oldName = resolveProfile(oldRef);
  validateName(newName);
  const profiles = listProfiles();
  if (profiles.includes(newName)) die(`profile "${newName}" already exists`);
  const wasActive = readActive(); // read before the rename invalidates oldName
  fs.mkdirSync(PROFILES_DIR, { recursive: true });
  fs.renameSync(profileFile(oldName), profileFile(newName));
  const meta = readMeta();
  if (meta[oldName]) {
    meta[newName] = meta[oldName];
    delete meta[oldName];
    writeMeta(meta);
  }
  if (wasActive === oldName) writeActive(newName);
  console.log(c.green('✔') + ` renamed profile ` + c.bold(oldName) + ` → ` + c.bold(newName));
}

// Run a single command as a profile, then restore the previous login.
// The live credential file is global, so during execution *every* wrangler
// invocation (any terminal) sees this profile — run such commands sequentially.
function cmdExec(ref, cmdArgs) {
  const name = resolveProfile(ref);
  const prevActive = readActive();
  const prevLive = readText(AUTH_FILE);
  syncBackActiveProfile();
  let exitCode = 0;
  let errMsg = null;
  try {
    fs.mkdirSync(CONFIG_DIR, { recursive: true });
    fs.copyFileSync(profileFile(name), AUTH_FILE);
    writeActive(name);
    console.log(c.dim(`→ running with profile "${name}"`));
    const r = spawnCmd(cmdArgs, { stdio: 'inherit' });
    if (r.error) {
      errMsg = `failed to run ${JSON.stringify(cmdArgs[0])}: ${r.error.message}`;
      exitCode = 1;
    } else {
      exitCode = r.status == null ? 1 : r.status;
    }
    // capture refresh-token rotations the command may have caused
    if (fs.existsSync(AUTH_FILE)) fs.copyFileSync(AUTH_FILE, profileFile(name));
  } finally {
    try {
      if (prevLive !== null) fs.writeFileSync(AUTH_FILE, prevLive, 'utf8');
      else fs.rmSync(AUTH_FILE, { force: true });
      writeActive(prevActive);
      console.log(
        c.dim(`← restored previous login${prevActive ? ` "${prevActive}"` : ''}`)
      );
    } catch (e) {
      console.log(
        c.yellow('warning:') + ` could not restore the previous login: ${e.message}`
      );
    }
  }
  if (errMsg) die(errMsg);
  process.exit(exitCode);
}

// ---------------------------------------------------------------------------
// OAuth token refresh — keeps profiles from ever going stale.
//
// Wrangler stores an access token (~1h life) + a refresh token per login.
// Wrangler only refreshes the *active* login, on demand; profiles sitting on
// the shelf keep ageing until their refresh token is refused. We replicate
// wrangler's own refresh call (public client id, no secret) so every profile
// can be renewed in place — without spawning wrangler and without touching
// the current login (except the profile that is active, which is updated
// in both places atomically).
// ---------------------------------------------------------------------------

const OAUTH_TOKEN_URL =
  process.env.WRANGLER_TOKEN_URL || 'https://dash.cloudflare.com/oauth2/token';
const OAUTH_CLIENT_ID =
  process.env.WRANGLER_CLIENT_ID || '54d11594-84e4-41aa-b438-e81b8fa78ee7';

function replaceTomlField(text, key, value) {
  const re = new RegExp(`^${key}\\s*=\\s*("[^"]*"|\\[[^\\]]*\\])`, 'm');
  if (!re.test(text)) return null;
  return text.replace(re, `${key} = ${value}`);
}

function hasTomlField(text, key) {
  return new RegExp(`^${key}\\s*=`, 'm').test(text);
}

async function refreshProfile(name) {
  // If this profile is active, wrangler may have rotated its tokens since the
  // profile was saved — sync the live file into the profile first, or our
  // stored refresh token might already be invalidated by that rotation.
  if (readActive() === name) syncBackActiveProfile();

  const file = profileFile(name);
  const text = readText(file);
  const auth = parseAuth(text);
  if (!auth || !auth.refreshToken) {
    throw unusableCredentials('profile has no refresh_token stored');
  }
  // Validate the fields we are going to rewrite BEFORE hitting the token
  // endpoint: a successful response rotates the refresh token server-side, so
  // failing to persist it afterwards would strand the profile.
  for (const key of ['oauth_token', 'refresh_token', 'expiration_time']) {
    if (!hasTomlField(text, key)) {
      throw unusableCredentials(
        `profile file is missing the "${key}" field — re-login to repair it`
      );
    }
  }

  const body = new URLSearchParams({
    grant_type: 'refresh_token',
    refresh_token: auth.refreshToken,
    client_id: OAUTH_CLIENT_ID,
  });
  let res;
  try {
    res = await fetch(OAUTH_TOKEN_URL, {
      method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
      body,
      // A hung connection must never leave the caller (and the GUI's
      // "refreshing" state) waiting forever.
      signal: AbortSignal.timeout(15000),
    });
  } catch (e) {
    throw new Error(`token endpoint unreachable: ${e.message}`);
  }
  const raw = await res.text();
  if (!res.ok) {
    let reason = raw.slice(0, 180);
    try {
      const j = JSON.parse(raw);
      if (j.error) reason = `${j.error}${j.error_description ? ': ' + j.error_description : ''}`;
    } catch {}
    if (/invalid_grant/i.test(reason)) {
      // The server has definitively rejected this refresh token; retrying
      // will never help, only `wrangler login` will.
      throw unusableCredentials(
        reason + ' — refresh token no longer accepted, re-login needed: `wsw login ' + name + '`'
      );
    }
    throw new Error(reason);
  }
  const data = JSON.parse(raw);
  if (!data.access_token) throw new Error('token endpoint returned no access_token');

  const expiresAt = new Date(
    Date.now() + (Number(data.expires_in) || 3600) * 1000
  ).toISOString();

  let out = text;
  const fields = [
    ['oauth_token', `"${data.access_token}"`],
    ['refresh_token', `"${data.refresh_token || auth.refreshToken}"`],
    ['expiration_time', `"${expiresAt}"`],
  ];
  if (data.scope && hasTomlField(out, 'scopes')) {
    fields.push([
      'scopes',
      `[ ${data.scope
        .split(' ')
        .filter(Boolean)
        .map((s) => `"${s}"`)
        .join(', ')} ]`,
    ]);
  }
  for (const [key, value] of fields) {
    const next = replaceTomlField(out, key, value);
    if (next === null) {
      throw unusableCredentials(`profile file is missing the "${key}" field`);
    }
    out = next;
  }

  const tmp = `${file}.tmp`;
  try {
    fs.writeFileSync(tmp, out, 'utf8');
    fs.copyFileSync(file, file + '.bak'); // one-generation safety net
    fs.renameSync(tmp, file);
  } finally {
    try {
      fs.rmSync(tmp, { force: true });
    } catch {}
  }
  if (readActive() === name) fs.writeFileSync(AUTH_FILE, out, 'utf8');

  return {
    name,
    expiresAt,
    rotatedRefreshToken: Boolean(data.refresh_token),
  };
}

async function cmdRefresh(ref, { json = false } = {}) {
  const targets = ref ? [resolveProfile(ref)] : listProfiles();
  if (targets.length === 0) {
    if (json) console.log(JSON.stringify({ results: [] }));
    else info(c.dim('no profiles saved yet — `wsw login` first'));
    return;
  }
  const results = [];
  for (const name of targets) {
    try {
      const r = await refreshProfile(name);
      clearNeedsLogin(name);
      results.push({
        name,
        ok: true,
        expiresAt: r.expiresAt,
        expiresInHours: Math.round(
          (new Date(r.expiresAt).getTime() - Date.now()) / 3600000
        ),
        rotatedRefreshToken: r.rotatedRefreshToken,
        needsLogin: false,
      });
    } catch (e) {
      if (e.unusable) {
        markNeedsLogin(
          name,
          /invalid_grant/i.test(e.message) ? 'invalid_grant' : 'credentials_unusable'
        );
      }
      results.push({
        name,
        ok: false,
        error: e.message,
        needsLogin: Boolean(e.unusable),
      });
    }
  }
  if (json) {
    if (results.some((r) => !r.ok)) process.exitCode = 1;
    console.log(JSON.stringify({ results }, null, 2));
  } else {
    for (const r of results) {
      if (r.ok) {
        const until = new Date(r.expiresAt).toLocaleString();
        info(
          c.green('✔') +
            ` ${c.bold(r.name)}  token 续期至 ${until}` +
            (r.rotatedRefreshToken ? c.dim(' (refresh token 已轮换)') : '')
        );
      } else {
        info(c.red('✗') + ` ${c.bold(r.name)}  ${r.error}`);
      }
    }
    const failed = results.filter((r) => !r.ok).length;
    if (failed) process.exitCode = 1;
    info(
      c.dim(
        `${results.length - failed}/${results.length} refreshed — run regularly (or leave the GUI open) to keep logins fresh`
      )
    );
  }
}

function cmdPath() {
  info(`auth file : ${AUTH_FILE}`);
  info(`profiles  : ${PROFILES_DIR}`);
  info(`active    : ${ACTIVE_FILE}`);
}

function help() {
  info(c.bold('wrangler-switch') + c.dim(` v${VERSION} — one-click wrangler account switcher`));
  info('');
  info(c.bold('Usage:'));
  info('  wsw                     interactive account picker');
  info('  wsw list                list saved profiles (--json for machine output)');
  info('  wsw use <name|#>        switch to a profile (--verify runs whoami)');
  info('  wsw refresh [name]      renew OAuth tokens (all profiles, or one) — no wrangler spawn');
  info('  wsw exec <name> -- <cmd> [args]   run one command as a profile, then restore');
  info('  wsw save [name]         save the current login (profile named by account email)');
  info('  wsw login [name]        `wrangler login`, then save it (named by account email)');
  info('  wsw current             show who is logged in');
  info('  wsw rename <old> <new>  rename a profile');
  info('  wsw delete <name|#>     delete a profile (--yes skips confirm)');
  info('  wsw logout              sync tokens back, then `wrangler logout`');
  info('  wsw path                show file locations');
  info('  wsw help                this help');
  info('');
  info(
    c.dim(
      `auth file: ${AUTH_FILE}`
    )
  );
}

// ---------------------------------------------------------------------------
// Interactive helpers
// ---------------------------------------------------------------------------

function ask(question, def) {
  const rl = readline.createInterface({
    input: process.stdin,
    output: process.stdout,
  });
  return new Promise((resolve) => {
    let done = false;
    const finish = (a) => {
      if (done) return;
      done = true;
      try {
        rl.close();
      } catch {}
      resolve(((a || '') + '').trim() || def);
    };
    rl.on('close', () => finish(''));
    rl.question(question, finish);
  });
}

// Non-TTY fallback: pick by number.
function askByNumber(title, items) {
  const rl = readline.createInterface({
    input: process.stdin,
    output: process.stdout,
  });
  return new Promise((resolve) => {
    let done = false;
    const finish = (a) => {
      if (done) return;
      done = true;
      try {
        rl.close();
      } catch {}
      const t = ((a || '') + '').trim();
      if (/^\d+$/.test(t)) {
        const v = Number(t);
        if (v >= 1 && v <= items.length) return resolve(v - 1);
      }
      resolve(-1);
    };
    rl.on('close', () => finish(''));
    const body = items.map((it, i) => `  ${i + 1}. ${it.label}`).join('\n');
    rl.question(`${title}\n${body}\nSelect 1-${items.length} (q = cancel): `, finish);
  });
}

// TTY menu with arrow keys; digits also work as a quick pick.
function menuSelect(title, items, initial = 0) {
  if (!process.stdout.isTTY || !process.stdin.isTTY) {
    return askByNumber(title, items);
  }
  const out = process.stdout;
  return new Promise((resolve) => {
    let sel = Math.min(Math.max(initial, 0), items.length - 1);
    let typed = '';
    let drawn = 0;
    let done = false;

    const finish = (value) => {
      if (done) return;
      done = true;
      process.stdin.removeListener('data', onKey);
      process.stdin.pause();
      try {
        process.stdin.setRawMode(false);
      } catch {}
      out.write('\n');
      resolve(value);
    };

    const draw = () => {
      if (drawn > 0) {
        out.write('\x1b[G\x1b[2K');
        for (let i = 1; i < drawn; i++) out.write('\x1b[1A\x1b[2K');
      }
      const lines = [c.cyan('?') + ' ' + c.bold(title) + c.dim('  (↑/↓ move · Enter switch · number · q cancel)'), ''];
      items.forEach((it, i) => {
        const cur = i === sel;
        const arrow = cur ? c.cyan('❯') : ' ';
        const num = c.dim(`${i + 1}`.padStart(2, ' '));
        lines.push(`${arrow} ${num} ${cur ? c.bold(it.label) : it.label}`);
      });
      if (typed) lines.push('', c.dim(`number: ${typed}_`));
      const body = lines.join('\n') + '\n';
      out.write(body);
      drawn = body.split('\n').length - 1;
    };

    const onKey = (ch) => {
      if (ch === '\r' || ch === '\n') {
        if (typed) {
          const v = Number(typed);
          typed = '';
          if (v >= 1 && v <= items.length) return finish(v - 1);
          return finish(sel);
        }
        return finish(sel);
      }
      if (ch === '\x03') {
        finish(-1);
        process.exit(130);
        return;
      }
      if (ch === '\x1b' || ch === 'q') return finish(-1);
      if (ch === '\x1b[A') {
        sel = (sel + items.length - 1) % items.length;
        typed = '';
      } else if (ch === '\x1b[B') {
        sel = (sel + 1) % items.length;
        typed = '';
      } else if (/^[0-9]$/.test(ch)) {
        typed += ch;
        const v = Number(typed);
        if (v >= 1 && v <= items.length && typed.length >= String(items.length).length) {
          const pick = v - 1;
          typed = '';
          return finish(pick);
        }
        if (v > items.length) typed = '';
      } else if (ch === '\x7f') {
        typed = typed.slice(0, -1);
      }
      draw();
    };

    process.stdin.setRawMode(true);
    process.stdin.resume();
    process.stdin.setEncoding('utf8');
    process.stdin.on('data', onKey);
    draw();
  });
}

async function interactive() {
  const active = readActive();
  const profiles = listProfiles();
  const items = profiles.map((name) => {
    const { text, ok } = expiryInfo(profileAuth(name));
    const expiry = ok === false ? c.red(text) : ok ? c.green(text) : c.dim(text);
    const email = emailOf(name);
    return {
      type: 'profile',
      name,
      label: `${name === active ? c.green('* ') : '  '}${name.padEnd(26)}${
        email ? c.dim(email.padEnd(28)) : ''
      }${expiry}`,
    };
  });
  items.push({ type: 'login', label: c.cyan('+ login a new account (wrangler login)') });

  const initial = Math.max(
    profiles.findIndex((p) => p === active),
    0
  );
  const pick = await menuSelect('Switch wrangler account', items, initial);
  if (pick < 0) {
    info(c.dim('cancelled'));
    return;
  }
  const item = items[pick];
  if (item.type === 'profile') {
    cmdUse(item.name, { verify: false });
    return;
  }
  await cmdLogin();
}

// ---------------------------------------------------------------------------
// Entry
// ---------------------------------------------------------------------------

async function main() {
  const argv = process.argv.slice(2);

  // exec/run needs the raw tail (it may contain "--" and child flags),
  // so parse it before the generic flag filtering below.
  if (argv[0] === 'exec' || argv[0] === 'run') {
    let i = 2; // argv[1] = profile
    if (argv[i] === '--') i++;
    const cmdArgs = argv.slice(i);
    if (!argv[1] || cmdArgs.length === 0) {
      die('usage: wsw exec <name|#> -- <command> [args...]');
    }
    cmdExec(argv[1], cmdArgs);
    return;
  }

  const flags = {
    verify: argv.includes('--verify') || argv.includes('-v'),
    yes: argv.includes('--yes') || argv.includes('-y'),
    json: argv.includes('--json'),
  };
  const args = argv.filter((a) => !a.startsWith('-'));
  const cmd = args[0];
  const rest = args.slice(1);

  switch (cmd) {
    case undefined:
      await interactive();
      break;
    case 'list':
    case 'ls':
      if (flags.json) cmdListJson();
      else cmdList();
      break;
    case 'use':
    case 'switch':
      if (!rest[0]) die('usage: wsw use <name|#>');
      cmdUse(rest[0], flags);
      break;
    case 'save':
    case 'add':
      await cmdSave(rest[0]);
      break;
    case 'login':
      await cmdLogin(rest[0]);
      break;
    case 'rename':
    case 'mv':
      if (rest.length < 2) die('usage: wsw rename <old-name> <new-name>');
      cmdRename(rest[0], rest[1]);
      break;
    case 'delete':
    case 'rm':
      if (!rest[0]) die('usage: wsw delete <name|#>');
      await cmdDelete(rest[0], flags);
      break;
    case 'current':
    case 'who':
      cmdCurrent();
      break;
    case 'refresh':
    case 'renew':
      await cmdRefresh(rest[0], flags);
      break;
    case 'logout':
      cmdLogout();
      break;
    case 'path':
      cmdPath();
      break;
    case 'help':
    case '--help':
    case '-h':
      help();
      break;
    case 'version':
    case '--version':
      info(VERSION);
      break;
    default:
      die(`unknown command "${cmd}" — try \`wsw help\``);
  }
}

main().catch((e) => die(e && e.message ? e.message : String(e)));
