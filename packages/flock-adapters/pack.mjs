// Build independent packages from native binaries. No install hooks or network downloads.
import { execFileSync } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const { version, license, repository } = JSON.parse(readFileSync(join(root, 'packages/flock-hub/package.json')));
const adapters = ['pi', 'claude', 'codebuddy', 'codex', 'grok', 'kimi', 'qoder', 'zcode', 'dsh', 'antigravity'];
const requested = process.argv.slice(2);
const selected = requested.length ? [...new Set(requested)] : adapters;
if (selected.some(name => !adapters.includes(name))) throw Error('Unsupported adapter');
const profile = process.env.FLOCK_PACK_DEBUG === '1' ? 'debug' : 'release';
const cargoDir = resolve(process.env.CARGO_TARGET_DIR || join(root, 'target'));
const targets = (process.env.FLOCK_PACK_TARGETS || 'native').split(',').map(raw => {
  const target = raw.trim();
  let os = process.platform, cpu = process.arch;
  let src = process.env.FLOCK_PACK_BIN || join(cargoDir, profile);
  if (target !== 'native') {
    const match = /^(aarch64|x86_64)-(apple-darwin|unknown-linux-gnu|pc-windows-msvc)$/.exec(target);
    if (!match) throw Error('Unsupported Cargo target: ' + target);
    os = { 'apple-darwin': 'darwin', 'unknown-linux-gnu': 'linux', 'pc-windows-msvc': 'win32' }[match[2]];
    cpu = match[1] === 'aarch64' ? 'arm64' : 'x64';
    src = join(cargoDir, target, profile);
  }
  const platform = { darwin: 'macos', win32: 'windows', linux: 'linux' }[os];
  const arch = { arm64: 'aarch64', x64: 'x86_64' }[cpu];
  if (!platform || !arch) throw Error('Unsupported host');
  return { src, os, cpu, dir: platform + '-' + arch };
});
if (new Set(targets.map(t => t.dir)).size !== targets.length) throw Error('Duplicate adapter target');
const dest = resolve(process.env.FLOCK_PACK_DIR || join(root, 'target/adapter-packs'));
mkdirSync(dest, { recursive: true });
const staging = mkdtempSync(join(tmpdir(), 'flock-pack-'));

try {
  for (const slug of selected) {
    const dir = join(staging, slug);
    for (const target of targets) {
      const executable = 'flock-adapter-' + slug + (target.os === 'win32' ? '.exe' : '');
      const bin = join(dir, 'bin', target.dir);
      mkdirSync(bin, { recursive: true });
      cpSync(join(target.src, executable), join(bin, executable));
    }
    cpSync(join(root, 'LICENSE'), join(dir, 'LICENSE'));
    const pkg = {
      name: '@flock-hub/adapter-' + slug, version, license, flockAdapter: 1,
      description: 'Flock ' + slug + ' adapter (protocol 1)',
      repository: { ...repository, directory: 'packages/flock-adapters' },
      os: [...new Set(targets.map(t => t.os))], cpu: [...new Set(targets.map(t => t.cpu))],
      files: ['bin', 'adapters'],
    };
    function addAssets(folder, files) {
      for (const file of files) {
        const asset = join('adapters', folder, file);
        cpSync(join(root, asset), join(dir, asset), { recursive: true, filter: src => !basename(src).includes('.test.') });
      }
    }
    if (slug === 'antigravity') {
      addAssets('antigravity-flock', ['plugin.json', 'mcp_config.json', 'hooks.json', 'assets',
        'rules', 'scripts', 'skills', 'sidecars/flock-wake/flock-sidecar.mjs', 'sidecars/flock-wake/sidecar.json']);
    }
    if (slug === 'dsh') {
      addAssets('dsh-plugin-flock', ['package.json', 'cordis.patch.yml', 'lib']);
      const ws = process.env.FLOCK_PACK_WS || join(root, 'adapters/dsh-plugin-flock/node_modules/ws');
      if (!existsSync(join(ws, 'package.json'))) throw Error('Build DSH and install its locked production dependencies first');
      const { version: wsVersion } = JSON.parse(readFileSync(join(ws, 'package.json')));
      pkg.dependencies = { ws: wsVersion };
      pkg.bundleDependencies = ['ws'];
      cpSync(ws, join(dir, 'node_modules/ws'), { recursive: true, dereference: true });
    }
    writeFileSync(join(dir, 'package.json'), JSON.stringify(pkg, null, 2));
    writeFileSync(join(dir, 'README.md'), '# ' + pkg.name + '\n\nInstall with `flock adapters install ' + slug + '` and restart the Hub.\n');
    const packed = JSON.parse(execFileSync(process.platform === 'win32' ? 'npm.cmd' : 'npm',
      ['pack', '--json', '--ignore-scripts'],
      { cwd: dir, encoding: 'utf8', shell: process.platform === 'win32',
        env: { ...process.env, npm_config_cache: join(staging, 'cache'), npm_config_offline: 'true' } }))[0];
    if (packed.files.some(f => basename(f.path).includes('.test.'))) throw Error('Unexpected test file in package');
    cpSync(join(dir, packed.filename), join(dest, packed.filename));
    console.log(join(dest, packed.filename));
  }
} finally {
  rmSync(staging, { recursive: true, force: true });
}
