import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import {loadConfig, parseConfig, toggle} from '../src/config/index.mjs';
import {MODULES, SECURITY, validateConfig} from '../src/config/schema.mjs';
import {ROOT, atomicWrite, local, pretty, readSmall, scratch, validateWorkspace, withEditLock} from '../src/core/workspace.mjs';
import {checkpointRow, runtimeSnapshot, saveRuntime} from '../src/state/index.mjs';
import {BridgeError, safeError} from '../src/core/errors.mjs';
import {buildRegistry} from '../src/core/app.mjs';
import {Registry} from '../src/core/registry.mjs';

const template = () => parseConfig(readSmall('config/flock-bridge.template.json'));
const code = error => err => err.code === error;

test('template is closed and least-privileged for every module', () => {
  const cfg = template();
  assert.deepEqual(cfg.security, SECURITY);
  assert.equal(cfg.modules.flock.url, 'http://127.0.0.1:47200');
  assert.equal(cfg.modules.ngrok.url, null);
  assert.deepEqual(Object.keys(cfg.modules), MODULES);
  for (const id of MODULES) assert.equal(cfg.modules[id].enabled, true);
});

for (const name of Object.keys(SECURITY)) {
  test('a changed ' + name + ' fails closed, even with modules off', () => {
    const cfg = template();
    for (const mod of Object.values(cfg.modules)) mod.enabled = false;
    cfg.security[name] = !cfg.security[name];
    assert.throws(() => validateConfig(cfg), code('CONFIG_INVALID'));
  });
}

test('unknown settings, invalid module flags, arbitrary addresses and modes are rejected', () => {
  for (const change of [
    cfg => delete cfg.security,
    cfg => cfg.modules.omp.enabled = 'true',
    cfg => cfg.modules.flock.url = 'http://localhost:47200',
    cfg => cfg.modules.flock.url = 'http://0.0.0.0:47200',
    cfg => cfg.modules.omp.mode = 'shell',
    cfg => cfg.modules.pi.timeoutMs = -3,
    cfg => cfg.modules.omp.timeoutMs = 120001,
    cfg => cfg.modules.omp.timeoutMs = 5000.5,
    cfg => cfg.modules.ngrok.extra = 1,
    cfg => cfg.modules.hermes.command = 'unused',
    cfg => cfg.extra = 1,
    cfg => cfg.modules.pi = null,
    cfg => cfg.modules = [],
    cfg => cfg.schemaVersion = 0,
    cfg => Object.setPrototypeOf(cfg.modules.omp, {inherited: 1}),
  ]) {
    const config = template();
    change(config);
    assert.throws(() => validateConfig(config), code('CONFIG_INVALID'));
  }
});

test('malformed JSON, escaped and duplicate keys never silently replace restrictions', () => {
  const json = pretty(template());
  for (const input of ['{', 'null', '[]', json.replace('"schemaVersion":', '"schemaVersion":2,"schemaVersion":'),
    json.replace('"enabled"', '"enab\\u006ced"'), json.replace('"security"', '"__proto__"')]) {
    assert.throws(() => parseConfig(input), code('CONFIG_INVALID'));
  }
});

test('toggle persists to an isolated file, preserves other settings and never mutates template', t => {
  const box = scratch(); t.after(() => box.cleanup());
  const file = box.relative + '/config.json';
  const original = template();
  assert.deepEqual(loadConfig(file), original);
  for (const id of MODULES) {
    assert.deepEqual(toggle(id, false, file), {module: id, enabled: false, scope: 'bridge_only'});
    assert.equal(loadConfig(file).modules[id].enabled, false);
    toggle(id, true, file);
    assert.deepEqual(loadConfig(file), original);
  }
  assert.deepEqual(template(), original);
  assert.throws(() => toggle('other', true, file), code('UNKNOWN_MODULE'));
  assert.throws(() => toggle('pi', false, 'config/flock-bridge.template.json'), code('INVALID_ARGUMENT'));
});

test('existing bad config is preserved, competing edits are blocked, locks are released', t => {
  const box = scratch(); t.after(() => box.cleanup());
  const file = box.relative + '/config.json';
  withEditLock(file, () => assert.throws(() => toggle('omp', false, file), code('CONFIG_BUSY')));
  atomicWrite(file, '{');
  assert.throws(() => toggle('pi', true, file), code('CONFIG_INVALID'));
  assert.equal(readSmall(file), '{');
  assert.equal(fs.existsSync(local(file + '.lock')), false);
  assert.throws(() => atomicWrite(file, 'replace', {exclusive: true}), code('ALREADY_EXISTS'));
  assert.equal(readSmall(file), '{');
});

test('partial temporary writes and failed exclusive publication leave the original intact', t => {
  const box = scratch(); t.after(() => box.cleanup());
  const file = box.relative + '/original.json';
  atomicWrite(file, 'original');
  const before = fs.readdirSync(box.dir);
  assert.throws(() => atomicWrite(file, 'second', {exclusive:true}), code('ALREADY_EXISTS'));
  assert.deepEqual(fs.readdirSync(box.dir), before);
  const write = fs.writeFileSync;
  t.mock.method(fs, 'writeFileSync', fd => {
    write(fd, 'partial');
    throw new Error('simulated write failure');
  });
  assert.throws(() => atomicWrite(file, 'replacement'), /simulated write failure/);
  assert.equal(readSmall(file), 'original');
  assert.deepEqual(fs.readdirSync(box.dir), before);
});

test('scratch removes its own partially created directory on setup failure', t => {
  const existing = scratch(); t.after(() => existing.cleanup());
  const mkdir = fs.mkdirSync;
  let partial;
  t.mock.method(fs, 'mkdirSync', (dir, options) => {
    if (path.basename(dir) === 'tmp') {
      partial = path.dirname(dir);
      assert.ok(fs.existsSync(path.join(partial, 'home')));
      throw new Error('simulated mkdir failure');
    }
    return mkdir(dir, options);
  });
  assert.throws(() => scratch(), /simulated mkdir failure/);
  assert.ok(partial && !fs.existsSync(partial));
  assert.ok(fs.existsSync(existing.home));
});

test('path restrictions prevent absolute paths, parent segments, device names, streams and junctions', t => {
  for (const file of ['state/../README.md', 'state/..\\other', 'C:\\other', '../state/x', 'state//x', 'state/file:stream',
    'state/CON', 'state/com1.log', 'unknown/file', 'state/.', 'state/dir./file']) {
    assert.throws(() => local(file), code('UNSAFE_PATH'));
  }
  const box = scratch(); t.after(() => box.cleanup());
  assert.equal(validateWorkspace(ROOT),ROOT);
  for (const bad of ['relative', ROOT.slice(0,3), '\\\\server\\share\\adapter', '\\\\?\\C:\\bridge', box.home, box.work]) {
    assert.throws(() => validateWorkspace(bad), code('UNSAFE_PATH'));
  }
  const nested = box.relative + '/candidate';
  fs.mkdirSync(local(nested + '/config'),{recursive:true});
  fs.mkdirSync(local(nested + '/src/core'),{recursive:true});
  const first = local(nested + '/src/core/workspace.mjs');
  const second = local(nested + '/config/flock-bridge.template.json');
  fs.writeFileSync(first,'');
  assert.throws(()=>validateWorkspace(local(nested)), code('UNSAFE_PATH'));
  fs.writeFileSync(second,'{}');
  assert.equal(validateWorkspace(local(nested)),local(nested));
  const hardLink = local(nested + '/alias.json');
  fs.linkSync(second,hardLink);
  assert.throws(()=>validateWorkspace(local(nested)), code('UNSAFE_PATH'));
  fs.unlinkSync(hardLink);
  const link = box.relative + '/link';
  const junction = local(link);
  fs.symlinkSync(local(nested), junction, 'junction');
  assert.throws(()=>validateWorkspace(junction),code('UNSAFE_PATH'));
  assert.throws(() => local(link + '/file'), code('UNSAFE_PATH'));
});

test('runtime and errors discard arbitrary process output and uncontrolled values', () => {
  const row = {id: 'omp', status: 'blocked', reason: 'NO_MODEL', version: '19.8.15',
    message: 'untrusted-payload', prompt: {result: 'blocked', reason: 'NO_MODEL', diagnostic: 'untrusted-payload', raw: 'untrusted-payload'}};
  const snapshot = runtimeSnapshot('smoke', [row]);
  assert.equal(JSON.stringify(snapshot).includes('untrusted-payload'), false);
  assert.deepEqual(snapshot.modules[0].prompt, {result: 'blocked', reason: 'NO_MODEL'});
  assert.throws(() => checkpointRow({...row, id: 'rogue'}), code('INVALID_ARGUMENT'));
  assert.equal(safeError(new Error('untrusted-payload')).code, 'IO_ERROR');
  assert.equal(JSON.stringify(safeError(new Error('untrusted-payload'))).includes('untrusted-payload'), false);
  assert.equal(new BridgeError('untrusted-payload').code, 'IO_ERROR');
  assert.equal(new BridgeError('PROCESS_TIMEOUT').retryable, true);
});

test('runtime writes only bounded observations and replaces previous snapshots', t => {
  const box = scratch(); t.after(() => box.cleanup());
  const output = box.relative + '/runtime.json';
  const rename = fs.renameSync;
  // Redirect publication without touching the current user's saved snapshot.
  t.mock.method(fs, 'renameSync', (tmp, target) => {
    assert.equal(target, local('state/runtime.json'));
    rename(tmp, local(output));
  });
  const row = {id:'flock', status:'healthy', version:'0.4.0-beta.5+build.1', pids:[10,11],
    healthProbe:{result:'passed', raw:'discard'}, health:{pid:10}, session:'discard'};
  const first = saveRuntime('smoke', [row]);
  assert.deepEqual(JSON.parse(readSmall(output)), first);
  assert.deepEqual(first.modules, [{id:'flock', status:'healthy', version:row.version, processCount:2,
    healthProbe:{result:'passed'}}]);
  const second = saveRuntime('doctor', [{id:'pi', status:'blocked', version:'invalid', reason:'discard'}]);
  assert.deepEqual(JSON.parse(readSmall(output)), {schemaVersion:1, updatedAt:second.updatedAt, operation:'doctor',
    modules:[{id:'pi', status:'blocked'}]});
});

test('registry excludes disabled modules from inspection, construction and calls', async () => {
  const cfg = template();
  for (const id of MODULES) cfg.modules[id].enabled = false;
  let inspected = false;
  const r = await buildRegistry(cfg, MODULES, async () => { inspected = true; });
  r.register('pi', () => assert.fail('disabled constructor'));
  const rows = await r.check();
  assert.equal(inspected, false);
  assert.ok(rows.every(row => row.status === 'disabled'));
  assert.throws(() => r.get('pi'), code('DISABLED'));
  assert.throws(() => r.get('bad'), code('UNKNOWN_MODULE'));
});

test('registry validates the interface and rejects duplicate registration', async () => {
  const reg = new Registry(template());
  assert.throws(() => reg.register('omp', () => ({id: 'omp'})), code('INTERFACE_UNVERIFIED'));
  const fake = {id: 'flock', healthCheck() { throw new Error('untrusted-payload'); }, discover() {}, getStatus() {}};
  reg.register('flock', () => fake);
  assert.throws(() => reg.register('flock', () => fake), code('CONFIG_INVALID'));
  assert.deepEqual(await reg.check(['flock']), [{id: 'flock', status: 'blocked', reason: 'IO_ERROR'}]);
});
