// Offline acceptance suite. Only temporary homes, locally packed binaries and mock CLIs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, existsSync, renameSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const windows = process.platform === 'win32';
const flock = process.env.FLOCK_TEST_BINARY || join(root, 'target/debug', windows ? 'flock.exe' : 'flock');
const packs = resolve(process.env.FLOCK_PACK_DIR || join(root, 'target/adapter-packs'));
const { version } = JSON.parse(readFileSync(join(root, 'packages/flock-hub/package.json')));
const tgz = slug => join(packs, `flock-hub-adapter-${slug}-${version}.tgz`);
const adapters = ['pi', 'claude', 'codebuddy', 'codex', 'grok', 'kimi', 'qoder', 'zcode', 'dsh', 'antigravity'];
function piBinaries(packageDir) {
  const bin = join(packageDir, 'bin');
  const platform = { darwin: 'macos', win32: 'windows', linux: 'linux' }[process.platform];
  return readdirSync(bin).filter(dir => dir.startsWith(platform + '-'))
    .map(dir => join(bin, dir, windows ? 'flock-adapter-pi.exe' : 'flock-adapter-pi'));
}
function sandbox(t, { defaultPrefix = false } = {}) {
  const home = mkdtempSync(join(tmpdir(), 'flock-plugins-'));
  t.after(() => rmSync(home, { recursive: true, force: true }));
  const prefix = defaultPrefix ? join(home, '.config/flock/adapters') : join(home, 'adapters');
  const env = {
    HOME: home, USERPROFILE: home,
    ...(defaultPrefix ? {} : { FLOCK_HOME: home, FLOCK_ADAPTER_PREFIX: prefix }),
    PATH: [join(home, 'bin'), dirname(process.execPath), ...(windows
      ? [join(process.env.SystemRoot, 'System32'), process.env.SystemRoot] : ['/usr/bin', '/bin'])].join(delimiter),
    ...(windows && { SystemRoot: process.env.SystemRoot, ComSpec: process.env.ComSpec,
      APPDATA: home, LOCALAPPDATA: home, TEMP: home, TMP: home, PATHEXT: process.env.PATHEXT }),
    npm_config_cache: join(home, 'cache'), npm_config_offline: 'true',
    npm_config_update_notifier: 'false',
  };
  const run = (cmd, args, fail = false) => {
    const res = spawnSync(cmd, args, { env, cwd: home, encoding: 'utf8', timeout: 60000 });
    if (res.error) throw res.error;
    assert.equal(res.status === 0, !fail, [cmd, ...args, res.stdout, res.stderr].join(' '));
    return fail ? res.stderr + res.stdout : res.stdout;
  };
  const cli = (...args) => JSON.parse(run(flock, ['--json', 'adapters', ...args]));
  const error = (...args) => run(flock, ['adapters', ...args], true);
  const npm = (...args) => {
    const flags = [...args, '--prefix', prefix, '--ignore-scripts', '--no-audit', '--no-fund'];
    return windows ? run(process.execPath, [join(dirname(process.execPath), 'node_modules/npm/bin/npm-cli.js'), ...flags])
      : run('npm', flags);
  };
  return { home, prefix, env, cli, error, npm, run };
}

test('direct npm install uses the default prefix outside the repository', t => {
  const { cli, home, npm } = sandbox(t, { defaultPrefix: true });
  const history = join(home, '.pi/agent/sessions/notes/history.txt');
  mkdirSync(dirname(history), { recursive: true });
  writeFileSync(history, 'preserve');
  npm('install', tgz('pi'));
  assert.equal(cli('list').find(row => row.adapter === 'pi').state, 'ready');
  npm('uninstall', '@flock-hub/adapter-pi');
  assert.equal(cli('list').find(row => row.adapter === 'pi').state, 'missing');
  assert.equal(readFileSync(history, 'utf8'), 'preserve');
});

test('managed install, upgrade, rollback, disable, uninstall, reinstall', t => {
  const { cli, error, home, prefix } = sandbox(t);
  const status = slug => cli('list').find(row => row.adapter === slug);
  const install = slug => cli('install', slug, '--from', tgz(slug));
  assert.equal(status('pi').state, 'missing');
  install('pi');
  assert.equal(status('pi').state, 'ready');
  assert.equal(status('kimi').state, 'missing');
  const config = join(home, '.pi/agent/mcp.json');
  const history = join(home, '.pi/agent/sessions/notes');
  mkdirSync(dirname(history), { recursive: true });
  writeFileSync(config, '{}');
  writeFileSync(history, 'preserve');
  const selection = () => JSON.parse(readFileSync(join(prefix, 'state/pi.json')));
  const first = selection().current;
  assert.match(error('install', 'pi', '--from', tgz('kimi')), /adapter|package/i);
  assert.equal(selection().current, first);
  assert.equal(status('pi').state, 'ready');
  install('pi');
  assert.notEqual(selection().current, first);
  cli('rollback', 'pi');
  assert.equal(selection().current, first);
  cli('disable', 'pi');
  assert.equal(status('pi').state, 'disabled');
  cli('enable', 'pi');
  assert.equal(status('pi').state, 'ready');
  install('kimi');
  cli('uninstall', 'pi');
  assert.equal(status('pi').state, 'missing');
  assert.equal(status('kimi').state, 'ready');
  assert.equal(readFileSync(config, 'utf8'), '{}');
  assert.equal(readFileSync(history, 'utf8'), 'preserve');
  install('pi');
  assert.equal(status('pi').state, 'ready');
});

test('managed Pi upgrade allows a slow first launch and reports the validated capabilities', { skip: windows }, t => {
  const { home, cli, run } = sandbox(t);
  run('tar', ['-xzf', tgz('pi')]);
  // Model a cold launch longer than the Hub's ordinary five-second startup budget.
  for (const entry of piBinaries(join(home, 'package'))) {
    renameSync(entry, entry + '.original');
    writeFileSync(entry, `#!/bin/sh
if [ ! -f "$HOME/starts" ]; then sleep 6; fi
echo start >> "$HOME/starts"
exec "$0.original"
`, { mode: 0o755 });
  }
  const candidate = join(home, 'candidate.tgz');
  run('tar', ['-czf', candidate, 'package']);
  cli('install', 'pi', '--from', tgz('pi'));
  const upgraded = cli('install', 'pi', '--from', candidate);
  assert.equal(upgraded.state, 'ready');
  assert.equal(upgraded.capabilities.supports_cli, true);
  assert.equal(readFileSync(join(home, 'starts'), 'utf8'), 'start\n');
});

test('managed DSH keeps a linked version until integration rollback', t => {
  const { home, env, cli, error, run } = sandbox(t);
  const alias = join(home, 'adapter alias');
  const actual = join(home, 'managed');
  mkdirSync(actual);
  symlinkSync(actual, alias, windows ? 'junction' : 'dir');
  env.FLOCK_ADAPTER_PREFIX = alias;
  const profile = join(home, '.dsh/profiles/desktop');
  mkdirSync(profile, { recursive: true });
  const link = join(profile, 'node_modules/dsh-plugin-flock');
  const patch = join(profile, 'cordis.patch.yml');
  writeFileSync(patch, '# existing settings\n');
  const install = () => cli('install', 'dsh', '--from', tgz('dsh'));
  assert.equal(install().state, 'ready');
  run(flock, ['apply', 'dsh']);
  assert.ok(existsSync(join(link, 'lib/host.js')));
  assert.match(error('uninstall', 'dsh'), /flock rollback dsh/);
  assert.equal(install().state, 'ready');
  assert.match(error('install', 'dsh', '--from', tgz('dsh')), /flock rollback dsh/);
  assert.ok(existsSync(join(link, 'lib/host.js')));
  run(flock, ['rollback', 'dsh']);
  assert.equal(readFileSync(patch, 'utf8'), '# existing settings\n');
  assert.equal(cli('uninstall', 'dsh').state, 'missing');
});

test('direct npm prefix, incompatible protocol and broken startup are isolated', t => {
  const { cli, npm, prefix } = sandbox(t);
  npm('install', tgz('pi'), tgz('kimi'));
  const status = slug => cli('list').find(row => row.adapter === slug);
  assert.equal(status('pi').state, 'ready');
  const dir = join(prefix, 'node_modules/@flock-hub/adapter-pi');
  const file = join(dir, 'package.json');
  const manifest = JSON.parse(readFileSync(file));
  writeFileSync(file, JSON.stringify({ ...manifest, flockAdapter: 99 }));
  assert.match(status('pi').detail, /incompatible/i);
  writeFileSync(file, JSON.stringify(manifest));
  for (const entry of piBinaries(dir)) {
    writeFileSync(entry, 'invalid executable');
    chmodSync(entry, 0o755);
  }
  assert.equal(status('pi').state, 'error');
  assert.equal(status('kimi').state, 'ready');
  npm('uninstall', '@flock-hub/adapter-pi');
  assert.equal(status('pi').state, 'missing');
  assert.equal(status('kimi').state, 'ready');
});

test('a broken non-Pi package does not block Pi startup or dispatch', { skip: windows }, t => {
  const ctx = sandbox(t);
  ctx.npm('install', tgz('pi'), tgz('kimi'));
  const kimiManifestPath = join(ctx.prefix, 'node_modules/@flock-hub/adapter-kimi/package.json');
  const kimiManifest = JSON.parse(readFileSync(kimiManifestPath));
  writeFileSync(kimiManifestPath, JSON.stringify({ ...kimiManifest, flockAdapter: 99 }));
  const rows = ctx.cli('list');
  assert.equal(rows.find(row => row.adapter === 'pi').state, 'ready');
  assert.match(rows.find(row => row.adapter === 'kimi').detail, /incompatible/i);

  const script = join(ctx.home, 'bin/pi');
  mkdirSync(dirname(script), { recursive: true });
  writeFileSync(script, `#!/bin/sh
case "$*" in *WAIT_FOR_CANCEL*) touch "$HOME/waiting"; exec /bin/sleep 20;; esac
echo '{"type":"session","version":3,"id":"pi-live"}'
echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"hello back"}],"stopReason":"stop"}}'
echo '{"type":"agent_settled","aborted":false}'
`, { mode: 0o755 });
  runIntegration(ctx, 'pi_package_round_trip');
});

function runIntegration(ctx, name) {
  const exe = process.env.FLOCK_TEST_INTEGRATION;
  assert.ok(exe, 'Use node packages/flock-adapters/test.mjs to build the matching test binary');
  const result = ctx.run(exe, ['--exact', name, '--ignored', '--nocapture', '--format=pretty']);
  // A missing test (e.g. a stale artifact or a cfg mismatch) also exits successfully.
  assert.match(result, /test result: ok\. 1 passed; 0 failed;/, `Rust test did not run: ${name}\n${result}`);
}

test('Pi dispatch, scan, asset targets and in-flight uninstall', { skip: windows }, t => {
  const ctx = sandbox(t);
  ctx.npm('install', tgz('pi'));
  const script = join(ctx.home, 'bin/pi');
  mkdirSync(dirname(script), { recursive: true });
  writeFileSync(script, `#!/bin/sh
case "$*" in *WAIT_FOR_CANCEL*) touch "$HOME/waiting"; exec /bin/sleep 20;; esac
echo '{"type":"session","version":3,"id":"pi-live"}'
echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"hello back"}],"stopReason":"stop"}}'
echo '{"type":"agent_settled","aborted":false}'
`, { mode: 0o755 });
  runIntegration(ctx, 'pi_package_round_trip');
  assert.equal(ctx.cli('list').find(r => r.adapter === 'pi').state, 'missing');
});

// Opt-in only. Pi itself parses the prompt and creates the session. Its input hook
// handles the turn before model selection, so this test needs no provider account.
if (process.env.FLOCK_TEST_PI) test('installed Pi CLI accepts and cancels offline turns', { skip: windows }, t => {
  const ctx = sandbox(t);
  ctx.npm('install', tgz('pi'));
  const extensions = join(ctx.home, '.pi/agent/extensions');
  mkdirSync(extensions, { recursive: true });
  mkdirSync(join(ctx.home, 'bin'));
  symlinkSync(resolve(process.env.FLOCK_TEST_PI), join(ctx.home, 'bin/pi'));
  ctx.env.PI_OFFLINE = '1';
  ctx.env.FLOCK_TEST_REAL_PI = '1';
  writeFileSync(join(extensions, 'offline.ts'), `
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
export default function (pi) {
  pi.on('input', async (input, ctx) => {
    if (input.text.includes('WAIT_FOR_CANCEL')) {
      writeFileSync(join(process.env.HOME, 'waiting'), String(process.pid));
      await new Promise(resolve => setTimeout(resolve, 20000));
    } else if (input.text.includes('hello')) {
      writeFileSync(join(process.env.HOME, 'accepted'), ctx.sessionManager.getSessionId());
    }
    return { action: 'handled' };
  });
}
`);
  runIntegration(ctx, 'pi_package_round_trip');
  assert.equal(ctx.cli('list').find(r => r.adapter === 'pi').state, 'missing');
});

test('Codex app-server receives the room approval decision', { skip: windows }, t => {
  const ctx = sandbox(t);
  assert.equal(ctx.cli('install', 'codex', '--from', tgz('codex')).peer, 'chatgpt');
  mkdirSync(join(ctx.home, 'bin'));
  writeFileSync(join(ctx.home, 'bin/codex'), `#!/bin/sh
set -eu
read -r initialize
echo '{"id":1,"result":{}}'
read -r initialized
read -r thread
echo '{"id":2,"result":{"thread":{"id":"approval-session"}}}'
read -r turn
echo '{"id":3,"result":{"turn":{"id":"t","status":"inProgress"}}}'
echo '{"id":4,"method":"item/fileChange/requestApproval","params":{"threadId":"approval-session","turnId":"t","itemId":"edit"}}'
read -r decision
printf '%s' "$decision" > "$HOME/decision.json"
echo '{"method":"item/agentMessage/delta","params":{"turnId":"t","delta":"kept unchanged"}}'
echo '{"method":"turn/completed","params":{"turn":{"id":"t","status":"completed"}}}'
`, { mode: 0o755 });
  runIntegration(ctx, 'codex_approval_round_trip');
  const decision = JSON.parse(readFileSync(join(ctx.home, 'decision.json')));
  assert.equal(decision.id, 4);
  assert.equal(decision.result.decision, 'decline');
});

test('ten npm packages, DSH WebSocket and Antigravity inbox', t => {
  const ctx = sandbox(t);
  ctx.npm('install', ...adapters.map(tgz));
  runIntegration(ctx, 'all_packages_preserve_identities');
  runIntegration(ctx, 'duplex_callbacks_and_independent_uninstall');
});

test('an exited worker is restarted on the next request', { skip: windows }, t => {
  const ctx = sandbox(t);
  ctx.npm('install', tgz('pi'));
  mkdirSync(join(ctx.home, 'bin'));
  writeFileSync(join(ctx.home, 'bin/pi'), `#!/bin/sh
echo run >> "$HOME/dispatches"
echo '{"type":"session","version":3,"id":"pi-once"}'
echo '{"type":"agent_settled","aborted":false}'
`, { mode: 0o755 });
  // The test host and the CLI can have different architectures under Rosetta.
  for (const entry of piBinaries(join(ctx.prefix, 'node_modules/@flock-hub/adapter-pi'))) {
    renameSync(entry, entry + '.original');
    writeFileSync(entry, `#!/usr/bin/env node
const fs = require('node:fs');
const child = require('node:child_process').spawn(__filename + '.original');
const { createInterface } = require('node:readline');
const lines = createInterface({ input: process.stdin });
let dispatch;
lines.on('line', line => {
  const req = JSON.parse(line).Request;
  if (req?.[1]?.Dispatch) dispatch = req[0];
  child.stdin.write(line + '\\n');
});
createInterface({ input: child.stdout }).on('line', line => {
  const reply = JSON.parse(line).Reply;
  if (reply && reply[0] === dispatch && reply[1].Ok?.delivered) {
    // Lose only the acknowledgement of a completed dispatch.
    fs.writeFileSync(process.env.HOME + '/reply-dropped', 'done');
    fs.renameSync(__filename + '.original', __filename);
    child.stdin.end();
    lines.close();
    process.stdin.destroy();
  } else {
    process.stdout.write(line + '\\n');
  }
});
`, { mode: 0o755 });
  }
  runIntegration(ctx, 'worker_exit_does_not_replay_a_request');
  assert.equal(readFileSync(join(ctx.home, 'dispatches'), 'utf8'), 'run\n');
});
