import fs from 'node:fs';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
import {randomUUID} from 'node:crypto';
import {spawnSync} from 'node:child_process';
import {POWERSHELL} from './child.mjs';
import {fail, guard} from './errors.mjs';

export const ADAPTER_PATH = 'adapters/windows-agent-bridge';
export const ROOT = path.resolve(fileURLToPath(new URL('../../', import.meta.url)));

export function validateWorkspace(root) {
  // Accept only an absolute, local drive path below its root. Reject UNC and
  // device namespaces before touching the filesystem, even for a missing path.
  guard(process.platform === 'win32' && typeof root === 'string' && path.isAbsolute(root)
    && /^[a-z]:\\/i.test(root) && path.resolve(root) !== path.parse(path.resolve(root)).root, 'UNSAFE_PATH');
  const stat = fs.lstatSync(root, {throwIfNoEntry: false});
  guard(stat?.isDirectory() && !stat.isSymbolicLink()
    && fs.realpathSync.native(root).toLowerCase() === path.resolve(root).toLowerCase(), 'UNSAFE_PATH');
  for (const marker of ['src/core/workspace.mjs', 'config/flock-bridge.template.json']) {
    const file = checkedPath(root, marker);
    guard(fs.lstatSync(file, {throwIfNoEntry: false})?.isFile(), 'UNSAFE_PATH');
  }
  // Node exposes junctions as symlinks, but some other Windows reparse tags
  // look like plain directories. Check the attributes separately, failing closed.
  guard(/^[a-z]:\\/i.test(POWERSHELL), 'UNSAFE_PATH');
  const check = spawnSync(POWERSHELL, ['-NoLogo', '-NoProfile', '-NonInteractive', '-Command',
    "$ErrorActionPreference='Stop'; if ([IO.File]::GetAttributes($env:BRIDGE_ROOT) -band [IO.FileAttributes]::ReparsePoint) { exit 1 }"],
  {windowsHide: true, shell: false, timeout: 10000, stdio: 'ignore',
    env: {SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR, BRIDGE_ROOT: root}});
  guard(check.status === 0, 'UNSAFE_PATH');
  return root;
}

validateWorkspace(ROOT);

// All caller-selectable names are relative to these workspace subdirectories.
// Don't follow junctions or symlinks, even for files under our own scratch directory.
function checkedPath(root, relative) {
  guard(typeof relative === 'string' && /^(config|state|scripts|tests|docs|src)\//.test(relative), 'UNSAFE_PATH');
  const parts = relative.split('/');
  let here = root;
  for (const part of parts) {
    guard(/^[a-z0-9_.-]+$/i.test(part) && !/[. ]$/.test(part)
      && !/^(?:con|aux|nul|prn|com[1-9]|lpt[1-9])(?:\.|$)/i.test(part), 'UNSAFE_PATH');
    here = path.join(here, part);
    const stat = fs.lstatSync(here, {throwIfNoEntry: false});
    guard(!stat || (!stat.isSymbolicLink() && (stat.isDirectory() || stat.nlink === 1)), 'UNSAFE_PATH');
  }
  return here;
}

export const local = relative => checkedPath(ROOT, relative);

export function readSmall(relative, max = 32768) {
  const filename = local(relative);
  const stat = fs.statSync(filename);
  guard(stat.isFile() && stat.size <= max, 'IO_ERROR');
  return fs.readFileSync(filename, 'utf8');
}

export function ensureDir(relative) {
  const dir = local(relative);
  fs.mkdirSync(dir, {recursive: true});
  return local(relative);
}

export function atomicWrite(relative, data, {exclusive = false} = {}) {
  const target = local(relative);
  const tmp = local(relative + '.' + randomUUID() + '.tmp');
  // Only clean up a file we actually created, including on a partial write.
  const fd = fs.openSync(tmp, 'wx', 0o600);
  let renamed = false;
  try {
    try { fs.writeFileSync(fd, data, 'utf8'); }
    finally { fs.closeSync(fd); }
    if (exclusive) {
      // Hard-linking the completed file gives atomic create-if-absent on NTFS.
      try { fs.linkSync(tmp, target); }
      catch (e) { if (e.code === 'EEXIST') fail('ALREADY_EXISTS'); throw e; }
    } else {
      fs.renameSync(tmp, target);
      renamed = true;
    }
  } finally {
    if (!renamed) fs.unlinkSync(tmp);
  }
}

export function withEditLock(relative, work) {
  const lock = local(relative + '.lock');
  let fd;
  try { fd = fs.openSync(lock, 'wx'); }
  catch (err) { if (err.code === 'EEXIST') fail('CONFIG_BUSY'); throw err; }
  try { return work(); }
  finally { fs.closeSync(fd); fs.unlinkSync(lock); }
}

export function scratch() {
  const parent = ensureDir('state/scratch');
  const dir = fs.mkdtempSync(path.join(parent, 'run-'));
  const relative = 'state/scratch/' + path.basename(dir);
  let closed = false;
  function cleanup() {
    if (closed) return;
    guard(local(relative) === dir && path.dirname(dir) === parent
      && /^run-[a-zA-Z0-9]{6}$/.test(path.basename(dir)), 'UNSAFE_PATH');
    // Only the fresh directory made above is removable. fs.rm does not follow links.
    fs.rmSync(dir, {recursive: true, force: true, maxRetries: 5, retryDelay: 100});
    closed = true;
  }
  let box;
  try {
    const home = ensureDir(relative + '/home');
    const work = ensureDir(relative + '/work');
    const temp = ensureDir(relative + '/tmp');
    const sessions = ensureDir(relative + '/sessions');
    box = Object.freeze({dir, home, work, temp, sessions, relative, cleanup});
    return box;
  } finally {
    if (!box) cleanup();
  }
}

export const pretty = obj => JSON.stringify(obj, null, 2) + '\n';
