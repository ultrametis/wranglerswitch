'use strict';

// Integration tests for the CLI. Every test runs against a throwaway
// XDG_CONFIG_HOME sandbox, so no real wrangler credentials are touched.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const http = require('node:http');
const { execFile } = require('node:child_process');
const { promisify } = require('node:util');

const execFileAsync = promisify(execFile);

const ROOT = path.join(__dirname, '..');
const CLI = path.join(ROOT, 'bin', 'wrangler-switch.js');
const AUTH_BODY = (access, refresh) =>
  `oauth_token = "${access}"\n` +
  `refresh_token = "${refresh}"\n` +
  'expiration_time = "2026-01-01T00:00:00.000Z"\n' +
  'scopes = [ "account:read" ]\n';

function sandbox() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'wsw-test-'));
  const wrangler = path.join(dir, '.wrangler');
  fs.mkdirSync(path.join(wrangler, 'config'), { recursive: true });
  fs.mkdirSync(path.join(wrangler, 'profiles'), { recursive: true });
  return {
    dir,
    wrangler,
    authFile: path.join(wrangler, 'config', 'default.toml'),
    profiles: path.join(wrangler, 'profiles'),
    writeAuth(access = 'access-1', refresh = 'refresh-1') {
      fs.writeFileSync(this.authFile, AUTH_BODY(access, refresh));
    },
    writeProfile(name, body) {
      fs.writeFileSync(path.join(this.profiles, `${name}.toml`), body);
    },
    // Async on purpose: the in-process fake token server must be able to
    // respond while the CLI runs.
    async run(args, extra = {}) {
      try {
        const { stdout, stderr } = await execFileAsync(
          process.execPath,
          [CLI, ...args],
          {
            encoding: 'utf8',
            maxBuffer: 8 * 1024 * 1024,
            env: {
              ...process.env,
              XDG_CONFIG_HOME: this.dir,
              WSW_SKIP_WHOAMI: '1',
              ...extra,
            },
          }
        );
        return { status: 0, stdout, stderr };
      } catch (e) {
        return {
          status: typeof e.code === 'number' ? e.code : 1,
          stdout: e.stdout || '',
          stderr: e.stderr || '',
        };
      }
    },
    cleanup() {
      fs.rmSync(this.dir, { recursive: true, force: true });
    },
  };
}

async function tokenServer(handler) {
  const server = http.createServer((req, res) => {
    let body = '';
    req.on('data', (d) => (body += d));
    req.on('end', () => handler(new URLSearchParams(body), res));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  return {
    url: `http://127.0.0.1:${port}/oauth2/token`,
    close: () => new Promise((resolve) => server.close(resolve)),
  };
}

test('list --json on an empty sandbox', async () => {
  const s = sandbox();
  try {
    const r = await s.run(['list', '--json']);
    assert.equal(r.status, 0, r.stderr);
    assert.deepEqual(JSON.parse(r.stdout), {
      active: null,
      loggedIn: false,
      profiles: [],
    });
  } finally {
    s.cleanup();
  }
});

test('save / list / rename / use / current / delete roundtrip', async () => {
  const s = sandbox();
  try {
    s.writeAuth();
    assert.equal((await s.run(['save', 'me@example.com'])).status, 0);

    let data = JSON.parse((await s.run(['list', '--json'])).stdout);
    assert.equal(data.active, 'me@example.com');
    assert.equal(data.profiles.length, 1);
    assert.equal(data.profiles[0].name, 'me@example.com');

    assert.equal(
      (await s.run(['rename', 'me@example.com', 'other@example.com'])).status,
      0
    );
    const renamed = JSON.parse((await s.run(['list', '--json'])).stdout);
    assert.equal(renamed.active, 'other@example.com');
    assert.equal(renamed.profiles[0].name, 'other@example.com');

    assert.equal((await s.run(['use', '1'])).status, 0);
    assert.match((await s.run(['current'])).stdout, /other@example\.com/);

    const deleted = await s.run(['delete', 'other@example.com', '-y']);
    assert.equal(deleted.status, 0);
    assert.match(deleted.stdout, /no longer/); // live login is still untracked
    data = JSON.parse((await s.run(['list', '--json'])).stdout);
    assert.deepEqual(data.profiles, []);
    assert.equal(data.active, null);
  } finally {
    s.cleanup();
  }
});

test('refresh renews tokens in place, rotates refresh token, keeps a .bak', async () => {
  const server = await tokenServer((params, res) => {
    assert.equal(params.get('grant_type'), 'refresh_token');
    assert.equal(params.get('client_id'), '54d11594-84e4-41aa-b438-e81b8fa78ee7');
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(
      JSON.stringify({
        access_token: 'ACCESS-2',
        refresh_token: 'REFRESH-2',
        expires_in: 3600,
        scope: 'account:read user:read',
      })
    );
  });
  const s = sandbox();
  try {
    s.writeAuth();
    await s.run(['save', 'a@example.com']);

    const r = await s.run(['refresh', '--json'], {
      WRANGLER_TOKEN_URL: server.url,
    });
    assert.equal(r.status, 0, r.stderr);
    const data = JSON.parse(r.stdout);
    assert.equal(data.results[0].ok, true);
    assert.equal(data.results[0].rotatedRefreshToken, true);
    // The GUI patches card expiry in place from this field.
    assert.equal(data.results[0].expiresInHours, 1);

    const profile = fs.readFileSync(
      path.join(s.profiles, 'a@example.com.toml'),
      'utf8'
    );
    assert.match(profile, /ACCESS-2/);
    assert.match(profile, /REFRESH-2/);
    assert.match(profile, /user:read/);
    assert.match(fs.readFileSync(s.authFile, 'utf8'), /REFRESH-2/);
    assert.ok(fs.existsSync(path.join(s.profiles, 'a@example.com.toml.bak')));
  } finally {
    await server.close();
    s.cleanup();
  }
});

test('refresh reports per-account failures in JSON even when it exits 1', async () => {
  const server = await tokenServer((params, res) => {
    if (params.get('refresh_token') === 'revoked') {
      res.writeHead(400, { 'content-type': 'application/json' });
      res.end(
        JSON.stringify({ error: 'invalid_grant', error_description: 'revoked' })
      );
      return;
    }
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ access_token: 'NEW', expires_in: 3600 }));
  });
  const s = sandbox();
  try {
    s.writeAuth('good-access', 'good-refresh');
    await s.run(['save', 'good@example.com']);
    s.writeProfile('dead@example.com', AUTH_BODY('old', 'revoked'));

    const r = await s.run(['refresh', '--json'], {
      WRANGLER_TOKEN_URL: server.url,
    });
    // The GUI relies on stdout being parseable despite the non-zero exit.
    assert.equal(r.status, 1);
    const results = JSON.parse(r.stdout).results;
    const good = results.find((x) => x.name === 'good@example.com');
    const dead = results.find((x) => x.name === 'dead@example.com');
    assert.equal(good.ok, true);
    assert.equal(dead.ok, false);
    assert.match(dead.error, /invalid_grant/);
    // Only a permanent rejection marks the profile; transient failures don't.
    assert.equal(dead.needsLogin, true);
    assert.equal(good.needsLogin, false);

    // The flag is persisted in meta.json and surfaced by `list --json`.
    const list = JSON.parse((await s.run(['list', '--json'])).stdout);
    assert.equal(
      list.profiles.find((p) => p.name === 'dead@example.com').needsLogin,
      true
    );
    assert.equal(
      list.profiles.find((p) => p.name === 'good@example.com').needsLogin,
      false
    );

    // Switching still swaps the file, but says up front that wrangler will
    // reject the credential instead of printing a bare success.
    const used = await s.run(['use', 'dead@example.com']);
    assert.equal(used.status, 0);
    assert.match(used.stdout, /refresh token was rejected/);

    // Saving a fresh login over the profile repairs it.
    s.writeAuth('fresh-access', 'fresh-refresh');
    assert.equal((await s.run(['save', 'dead@example.com'])).status, 0);
    const repaired = JSON.parse((await s.run(['list', '--json'])).stdout);
    assert.equal(
      repaired.profiles.find((p) => p.name === 'dead@example.com').needsLogin,
      false
    );
  } finally {
    await server.close();
    s.cleanup();
  }
});

test('server errors are transient and do not demand a re-login', async () => {
  const server = await tokenServer((_params, res) => {
    res.writeHead(500, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ error: 'internal_error' }));
  });
  const s = sandbox();
  try {
    s.writeAuth();
    await s.run(['save', 'flaky@example.com']);

    const r = await s.run(['refresh', '--json'], {
      WRANGLER_TOKEN_URL: server.url,
    });
    assert.equal(r.status, 1);
    const [result] = JSON.parse(r.stdout).results;
    assert.equal(result.ok, false);
    assert.equal(result.needsLogin, false);

    const list = JSON.parse((await s.run(['list', '--json'])).stdout);
    assert.equal(list.profiles[0].needsLogin, false);
  } finally {
    await server.close();
    s.cleanup();
  }
});

test('refresh validates required fields before calling the endpoint', async () => {
  let hits = 0;
  const server = await tokenServer((_params, res) => {
    hits++;
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ access_token: 'X', expires_in: 3600 }));
  });
  const s = sandbox();
  try {
    s.writeProfile(
      'broken@example.com',
      'oauth_token = "a"\nrefresh_token = "b"\n' // no expiration_time
    );
    const r = await s.run(['refresh', '--json'], {
      WRANGLER_TOKEN_URL: server.url,
    });
    assert.equal(r.status, 1);
    const [result] = JSON.parse(r.stdout).results;
    assert.equal(result.ok, false);
    assert.match(result.error, /expiration_time/);
    assert.equal(hits, 0, 'endpoint must not rotate tokens we cannot persist');
  } finally {
    await server.close();
    s.cleanup();
  }
});

test('exec runs with the target profile, forwards spaced args, then restores', async () => {
  const s = sandbox();
  try {
    s.writeAuth('original', 'r1');
    s.writeProfile('other@example.com', AUTH_BODY('other', 'r2'));
    const inspector = path.join(s.dir, 'inspect.js');
    fs.writeFileSync(
      inspector,
      [
        "const fs = require('fs');",
        "const p = require('path').join(process.env.XDG_CONFIG_HOME, '.wrangler', 'config', 'default.toml');",
        "console.log('ARGS=' + process.argv.slice(2).join('|'));",
        "console.log('TOKEN=' + (fs.readFileSync(p, 'utf8').match(/oauth_token = \"([^\"]+)\"/) || [])[1]);",
      ].join('\n')
    );

    const r = await s.run([
      'exec',
      'other@example.com',
      '--',
      process.execPath,
      inspector,
      'hello world',
      'a&b',
    ]);
    assert.equal(r.status, 0, r.stderr);
    assert.match(r.stdout, /ARGS=hello world\|a&b/);
    assert.match(r.stdout, /TOKEN=other/);
    assert.match(fs.readFileSync(s.authFile, 'utf8'), /original/);
  } finally {
    s.cleanup();
  }
});

test('versions stay in sync', () => {
  const pkg = JSON.parse(fs.readFileSync(path.join(ROOT, 'package.json'), 'utf8'));
  const cli = fs.readFileSync(CLI, 'utf8').match(/const VERSION = '([^']+)'/)[1];
  const cargo = fs
    .readFileSync(path.join(ROOT, 'gui', 'Cargo.toml'), 'utf8')
    .match(/^version = "([^"]+)"/m)[1];
  assert.equal(pkg.version, cli);
  assert.equal(pkg.version, cargo);
});
