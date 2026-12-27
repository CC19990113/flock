import assert from 'node:assert/strict';
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import {
  FlockSidecarWorker,
  resolveFlockBaseUrl,
  validSessionId,
  resolveAgentApiBinary,
  runAgentApiSendMessage,
  sanitizeCmdBatchArg,
} from './flock-sidecar.mjs';

function createTempDir() {
  return mkdtempSync(join(tmpdir(), 'flock-sidecar-test-'));
}

test('resolveAgentApiBinary supports FLOCK_AGENTAPI_BIN override and PATH lookup', () => {
  const dir = createTempDir();
  try {
    const binName = process.platform === 'win32' ? 'agentapi.exe' : 'agentapi';
    const fakeBin = join(dir, binName);
    writeFileSync(fakeBin, 'stub');
    if (process.platform !== 'win32') {
      chmodSync(fakeBin, 0o755);
    }

    assert.equal(resolveAgentApiBinary({ FLOCK_AGENTAPI_BIN: fakeBin, PATH: '' }), fakeBin);
    assert.equal(resolveAgentApiBinary({ FLOCK_AGENTAPI_BIN: join(dir, 'missing'), PATH: '' }), null);
    assert.equal(resolveAgentApiBinary({ PATH: dir }), fakeBin);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('FlockSidecarWorker executes send-message with passive polling in an empty home and reports ok', async () => {
  const dir = createTempDir();
  const capturedFile = join(dir, 'captured.json');
  const mockAgentApi = join(dir, 'mock-agentapi.mjs');
  writeFileSync(
    mockAgentApi,
    `import { writeFileSync } from 'node:fs';
writeFileSync(${JSON.stringify(capturedFile)}, JSON.stringify(process.argv.slice(2)));
process.stdout.write('delivered ok\\n');
`,
  );

  const authRequests = [];
  const results = [];
  const promptText = 'Line 1: 你好\n{"json": true}\nLine 3: end';
  const server = http.createServer((req, res) => {
    if (req.method === 'GET' && req.url?.startsWith('/api/v1/adapters/antigravity/sidecar/next-command')) {
      authRequests.push({
        auth: req.headers.authorization,
        passive: req.headers['x-flock-passive'],
        url: req.url,
      });
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          timed_out: false,
          command: {
            command_id: 'scmd-ok-1',
            kind: 'send_message',
            conversation_id: 'conv-wake-123',
            prompt: promptText,
          },
        }),
      );
      return;
    }
    if (req.method === 'POST' && req.url === '/api/v1/adapters/antigravity/sidecar/result') {
      let body = '';
      req.setEncoding('utf8');
      req.on('data', (chunk) => {
        body += chunk;
      });
      req.on('end', () => {
        results.push({
          auth: req.headers.authorization,
          body: JSON.parse(body),
        });
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: true, matched: true }));
      });
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const addr = server.address();
    const worker = new FlockSidecarWorker({
      baseUrl: `http://127.0.0.1:${addr.port}`,
      pollTimeoutSecs: 5,
      env: {
        FLOCK_HOME: dir,
        FLOCK_AGENTAPI_BIN: mockAgentApi,
      },
      log: () => {},
    });

    const outcome = await worker.pollOnce();
    assert.equal(outcome.status, 'ok');
    assert.equal(outcome.commandId, 'scmd-ok-1');
    assert.equal(authRequests.length, 1);
    assert.equal(authRequests[0].auth, undefined);
    assert.equal(authRequests[0].passive, '1');
    assert.match(authRequests[0].url, /agentapi_available=true/);

    const capturedArgs = JSON.parse(readFileSync(capturedFile, 'utf8'));
    assert.deepEqual(capturedArgs, ['send-message', 'conv-wake-123', promptText]);

    assert.equal(results.length, 1);
    assert.equal(results[0].auth, undefined);
    assert.equal(results[0].body.command_id, 'scmd-ok-1');
    assert.equal(results[0].body.ok, true);
    assert.match(results[0].body.stdout, /delivered ok/);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    rmSync(dir, { recursive: true, force: true });
  }
});

test('FlockSidecarWorker reports non-zero agentapi exit as ok=false with stderr', async () => {
  const dir = createTempDir();
  const mockAgentApi = join(dir, 'mock-agentapi-fail.mjs');
  writeFileSync(
    mockAgentApi,
    `process.stderr.write('cross-project denied\\n');
process.exit(2);
`,
  );

  const results = [];
  const server = http.createServer((req, res) => {
    if (req.method === 'GET' && req.url?.startsWith('/api/v1/adapters/antigravity/sidecar/next-command')) {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          timed_out: false,
          command: {
            command_id: 'scmd-err-1',
            kind: 'send_message',
            conversation_id: 'conv-wake-456',
            prompt: 'ping',
          },
        }),
      );
      return;
    }
    if (req.method === 'POST' && req.url === '/api/v1/adapters/antigravity/sidecar/result') {
      let body = '';
      req.setEncoding('utf8');
      req.on('data', (chunk) => {
        body += chunk;
      });
      req.on('end', () => {
        results.push(JSON.parse(body));
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: true, matched: true }));
      });
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const addr = server.address();
    const worker = new FlockSidecarWorker({
      baseUrl: `http://127.0.0.1:${addr.port}`,
      pollTimeoutSecs: 5,
      env: {
        FLOCK_HOME: dir,
        FLOCK_AGENTAPI_BIN: mockAgentApi,
      },
      log: () => {},
    });

    const outcome = await worker.pollOnce();
    assert.equal(outcome.status, 'ok');
    assert.equal(outcome.commandId, 'scmd-err-1');
    assert.equal(results.length, 1);
    assert.equal(results[0].command_id, 'scmd-err-1');
    assert.equal(results[0].ok, false);
    assert.match(results[0].error, /cross-project denied/);
    assert.match(results[0].stderr, /cross-project denied/);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    rmSync(dir, { recursive: true, force: true });
  }
});

test('sanitizeCmdBatchArg collapses newlines, replaces quotes and %, and truncates long text', () => {
  const raw = 'Line1\r\nLine2\n"quoted" & | > < %PATH%';
  const out = sanitizeCmdBatchArg(raw);
  assert.ok(!/[\r\n]/.test(out), 'must not contain newlines');
  assert.ok(!out.includes('"'), 'must not contain double quotes');
  assert.ok(!out.includes('%'), 'must not contain ASCII percent');
  assert.equal(out, "Line1  Line2  'quoted' & | > < ％PATH％");

  const longText = 'a'.repeat(50);
  const truncated = sanitizeCmdBatchArg(longText, 20);
  assert.ok(truncated.startsWith('a'.repeat(20)));
  assert.match(truncated, /truncated for Windows \.cmd limit/);
});

for (const ext of ['cmd', 'bat']) test(
  'runAgentApiSendMessage preserves multiline prompt through Windows .' + ext + ' shim',
  { skip: process.platform !== 'win32' },
  async () => {
    const dir = createTempDir();
    try {
      const capturedFile = join(dir, 'captured-cmd.json');
      const helperScript = join(dir, 'capture.mjs');
      const shimPath = join(dir, 'agentapi shim.' + ext);
      writeFileSync(
        helperScript,
        `import { writeFileSync } from 'node:fs';
writeFileSync(${JSON.stringify(capturedFile)}, JSON.stringify(process.argv.slice(2)));
`,
      );
      writeFileSync(shimPath, `@echo off\r\n"${process.execPath}" "${helperScript}" %*\r\n`);

      const prompt = 'Line1: header\nLine2: {"k":"v"} & | > < %PATH%\nLine3: end';
      const outcome = await runAgentApiSendMessage(shimPath, 'conv-cmd-1', prompt, 10_000);
      assert.equal(outcome.ok, true, outcome.error || outcome.stderr);

      const captured = JSON.parse(readFileSync(capturedFile, 'utf8'));
      assert.equal(captured[0], 'send-message');
      assert.equal(captured[1], 'conv-cmd-1');
      assert.match(captured[2], /Line1: header/);
      assert.match(captured[2], /Line2:/);
      assert.match(captured[2], /Line3: end/);
      const compact = 'one&two|three';
      const second = await runAgentApiSendMessage(shimPath, 'conv-2', compact);
      assert.equal(second.ok, true);
      assert.deepEqual(JSON.parse(readFileSync(capturedFile, 'utf8')), ['send-message', 'conv-2', compact]);
      assert.ok(!captured[2].includes(process.env.SystemRoot || 'C:\\Windows'), '%PATH% must not expand');
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  },
);

test('restricts both address inputs to loopback HTTP origins', () => {
  for (const [raw, expected] of [
    ['127.0.0.1:47200', 'http://127.0.0.1:47200'],
    ['https://localhost:8443', 'https://localhost:8443'],
    ['http://[::1]:81', 'http://[::1]:81'],
    ['127.0.0.2', 'http://127.0.0.2'],
  ]) assert.equal(resolveFlockBaseUrl({ FLOCK_ADDR: raw }), expected);
  for (const raw of [
    'https://example.invalid', '0.0.0.0', 'localhost.example.invalid', '127.0.0.1:0',
    '127.0.0.1:65536', 'http://@localhost', 'localhost/path', 'localhost/..',
    'localhost?', 'localhost#', 'file://localhost', 'http://127.1', 'localhost\n',
    'localhost\\path', '[::]', ' localhost', '127.0.0.1:80/',
  ]) {
    assert.throws(() => resolveFlockBaseUrl({ FLOCK_ADDR: raw }));
    assert.throws(() => new FlockSidecarWorker({ baseUrl: raw }));
  }
});

test('rejects invalid IDs before spawning a process or reporting success', async () => {
  assert.ok(validSessionId('a'.repeat(128)));
  assert.ok(validSessionId('A_1:r.2-x'));
  for (const bad of [null, 42, '', '.', '..', 'a'.repeat(129), 'bad id', ' id', 'id ',
    'a\n', 'a\rb', 'a\tb', 'a&b', 'a|b', 'a;b', 'a^b', 'a%b', 'a!b', 'a"b', 'a/b', '中文']) {
    assert.equal(validSessionId(bad), false);
    const outcome = await runAgentApiSendMessage('unused', bad, 'hello');
    assert.equal(outcome.error, 'Invalid conversation_id');
  }
  const dir = createTempDir();
  try {
    for (const field of ['conversation_id', 'session_id']) {
      const command = { command_id: 'reject', kind: 'send_message', conversation_id: 'abc', [field]: 'a b' };
      let result;
      const worker = new FlockSidecarWorker({
        env: { FLOCK_HOME: dir, FLOCK_AGENTAPI_BIN: process.execPath },
        fetchImpl: async (_, init) => {
          if (init.method === 'GET') return Response.json({ command });
          result = JSON.parse(init.body);
          return Response.json({ ok: true });
        },
      });
      await worker.pollOnce();
      assert.equal(result.ok, false);
      assert.match(result.error, /Invalid sidecar/);
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('concurrent and repeated commands share execution even after a lost POST', async () => {
  const dir = createTempDir();
  try {
    const calls = join(dir, 'calls');
    const bin = join(dir, 'send.mjs');
    writeFileSync(bin, "import { appendFileSync } from 'node:fs'; appendFileSync(" +
      JSON.stringify(calls) + ", 'x');");
    const command = { command_id: 'same', kind: 'send_message', conversation_id: 'abc', prompt: 'hello' };
    const posts = [];
    const worker = new FlockSidecarWorker({
      env: { FLOCK_HOME: dir, FLOCK_AGENTAPI_BIN: bin },
      fetchImpl: async (_, init) => {
        assert.equal(init.redirect, 'error');
        if (init.method === 'GET') return Response.json({ command });
        posts.push(init.body);
        if (posts.length === 1) throw new Error('lost response');
        if (posts.length === 2) return new Response(null, { status: 503 });
        return Response.json({ ok: true });
      },
    });
    const concurrent = await Promise.all([worker.pollOnce(), worker.pollOnce()]);
    assert.ok(concurrent.every((r) => r.status === 'ok'));
    assert.equal((await worker.pollOnce()).status, 'ok');
    assert.equal(posts.length, 5);
    assert.equal(new Set(posts).size, 1);
    assert.equal(JSON.parse(posts[0]).ok, true);
    assert.equal(readFileSync(calls, 'utf8'), 'x');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('delivery timeouts are uncertain and failed reporting is bounded', async () => {
  const dir = createTempDir();
  try {
    const bin = join(dir, 'wait.mjs');
    writeFileSync(bin, 'setTimeout(() => {}, 5000);');
    let posts = 0;
    const worker = new FlockSidecarWorker({
      env: { FLOCK_HOME: dir, FLOCK_AGENTAPI_BIN: bin },
      agentApiTimeoutMs: 30,
      fetchImpl: async (_, init) => {
        if (init.method === 'GET') return Response.json({
          command: { command_id: 'slow', kind: 'send_message', conversation_id: 'abc' },
        });
        const body = JSON.parse(init.body);
        assert.equal(body.uncertain, true);
        assert.equal(body.ok, false);
        posts++;
        return new Response(null, { status: 503 });
      },
    });
    assert.equal((await worker.pollOnce()).status, 'error');
    assert.equal(posts, 3);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
