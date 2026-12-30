import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));

test('one Pi archive selects exactly the requested Cargo targets', t => {
  const root = mkdtempSync(join(tmpdir(), 'flock packs '));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const targets = {
    'aarch64-apple-darwin': 'macos-aarch64',
    'x86_64-apple-darwin': 'macos-x86_64',
    'x86_64-unknown-linux-gnu': 'linux-x86_64',
    'aarch64-unknown-linux-gnu': 'linux-aarch64',
    'x86_64-pc-windows-msvc': 'windows-x86_64',
  };
  const worker = dir => 'flock-adapter-pi' + (dir.startsWith('windows') ? '.exe' : '');
  for (const [target, dir] of Object.entries(targets)) {
    const src = join(root, target, 'release');
    mkdirSync(src, { recursive: true });
    writeFileSync(join(src, worker(dir)), target);
    writeFileSync(join(src, 'flock-adapter-kimi'), 'unrelated');
  }
  const dest = join(root, 'output packs');
  const env = { ...process.env, CARGO_TARGET_DIR: root, FLOCK_PACK_DIR: dest,
    FLOCK_PACK_DEBUG: '0', FLOCK_PACK_BIN: join(root, 'unused'),
    FLOCK_PACK_TARGETS: Object.keys(targets).join(','), npm_config_offline: 'true' };
  execFileSync(process.execPath, [join(here, 'pack.mjs'), 'pi'], { env });
  const files = readdirSync(dest);
  assert.equal(files.length, 1);
  execFileSync('tar', ['-xzf', join(dest, files[0]), '-C', root]);
  const pkg = join(root, 'package');
  const manifest = JSON.parse(readFileSync(join(pkg, 'package.json')));
  assert.equal(manifest.name, '@flock-hub/adapter-pi');
  assert.deepEqual(manifest.os.sort(), ['darwin', 'linux', 'win32']);
  assert.deepEqual(manifest.cpu.sort(), ['arm64', 'x64']);
  assert.deepEqual(readdirSync(join(pkg, 'bin')).sort(), Object.values(targets).sort());
  for (const [target, dir] of Object.entries(targets)) {
    const bin = join(pkg, 'bin', dir);
    assert.deepEqual(readdirSync(bin), [worker(dir)]);
    assert.equal(readFileSync(join(bin, worker(dir)), 'utf8'), target);
  }
});
