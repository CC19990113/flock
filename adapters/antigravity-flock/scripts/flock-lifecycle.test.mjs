import test from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { FlockSidecarWorker, runAgentApiSendMessage } from '../sidecars/flock-wake/flock-sidecar.mjs';

function scratch(t) {
  const dir = mkdtempSync(join(tmpdir(), 'flock-lifecycle-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

const hook = fileURLToPath(new URL('./flock-hook.mjs', import.meta.url));
function invokeHook(dir, leaveOpen) {
  const child = spawn(process.execPath, [hook, 'Stop'], {
    env: { HOME: dir, XDG_CONFIG_HOME: dir, PATH: dir, FLOCK_BIN: dir },
    timeout: 6000,
  });
  if (!leaveOpen) child.stdin.end('{}');
  return new Promise((resolve, reject) => {
    let stdout = '';
    child.stdout.setEncoding('utf8').on('data', chunk => { stdout += chunk; });
    child.once('error', reject);
    child.once('close', code => resolve({ code, stdout }));
  });
}

test('hook fails open when stdin remains open', async t => {
  assert.deepEqual(await invokeHook(scratch(t), true), { code: 0, stdout: '{}\n' });
});

test('hook skips directories and drains large JSON output', { skip: process.platform === 'win32' }, async t => {
  const dir = scratch(t);
  writeFileSync(join(dir, 'flock'), '#!' + process.execPath + '\n' +
    "process.stdout.write(JSON.stringify({text:'a'.repeat(200000)}))", { mode: 0o700 });
  const { code, stdout } = await invokeHook(dir, false);
  assert.equal(code, 0);
  assert.equal(JSON.parse(stdout).text?.length, 200000);
});

function worker(t, fetchImpl) {
  return new FlockSidecarWorker({
    env: { FLOCK_AGENTAPI_BIN: process.execPath, FLOCK_HOME: scratch(t) }, fetchImpl,
  });
}

test('poll drains errors, backs off malformed replies and resets only on success', async t => {
  let cancelled = false;
  const responses = [
    new Response(new ReadableStream({ cancel() { cancelled = true; } }), { status: 503 }),
    new Response('{'), Response.json({}), Response.json({ timed_out: true }), new Response('{'),
  ];
  const sidecar = worker(t, async () => responses.shift());
  const waits = [];
  for (let i = 0; i < 5; i++) waits.push((await sidecar.pollOnce()).backoffMs);
  assert.equal(cancelled, true);
  assert.deepEqual(waits, [1000, 2000, 4000, 500, 1000]);
});

test('abort interrupts an owned agentapi child', async t => {
  const file = join(scratch(t), 'agent.mjs');
  writeFileSync(file, 'setInterval(() => {}, 1000)', { mode: 0o700 });
  const controller = new AbortController();
  const pending = runAgentApiSendMessage(file, 'conversation', 'hello', 3000, controller.signal);
  controller.abort();
  const outcome = await pending;
  assert.equal(outcome.uncertain, true);
  assert.equal(outcome.error, 'agentapi cancelled');
});

test('abort interrupts a result POST without retrying', async t => {
  const controller = new AbortController();
  let posts = 0;
  const sidecar = worker(t, async (_, options) => {
    if (options.method === 'GET') return Response.json({ command: { command_id: 'one', kind: 'unknown' } });
    posts++;
    controller.abort();
    options.signal.throwIfAborted();
    return new Response(null, { status: 204 });
  });
  assert.equal((await sidecar.pollOnce(controller.signal)).status, 'aborted');
  assert.equal(posts, 1);
});

test('abort interrupts the result retry delay', async t => {
  const controller = new AbortController();
  let posts = 0;
  const sidecar = worker(t, async (_, options) => {
    if (options.method === 'GET') return Response.json({ command: { command_id: 'two', kind: 'unknown' } });
    posts++;
    setImmediate(() => controller.abort());
    return new Response(null, { status: 503 });
  });
  assert.equal((await sidecar.pollOnce(controller.signal)).status, 'aborted');
  assert.equal(posts, 1);
});
