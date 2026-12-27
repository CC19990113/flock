import assert from 'node:assert/strict';
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import {
  FlockSidecarWorker,
  isValidSessionId,
  normalizeFlockBaseUrl,
  resolveAgentApiBinary,
  resolveFlockBaseUrl,
  runAgentApiSendMessage,
  sanitizeCmdBatchArg,
} from './flock-sidecar.mjs';

function createTempDir() {
  return mkdtempSync(join(tmpdir(), 'flock-sidecar-test-'));
}

test('resolveFlockBaseUrl accepts only canonical loopback http(s) origins', () => {
  assert.equal(resolveFlockBaseUrl({ FLOCK_ADDR: '127.0.0.1:47200' }), 'http://127.0.0.1:47200');
  assert.equal(resolveFlockBaseUrl({ FLOCK_ADDR: 'HTTP://LOCALHOST:47200' }), 'http://localhost:47200');
  assert.equal(resolveFlockBaseUrl({ FLOCK_ADDR: 'http://localhost.:47200' }), 'http://localhost.:47200');
  assert.equal(resolveFlockBaseUrl({ FLOCK_ADDR: 'https://[::1]:47200' }), 'https://[::1]:47200');
  assert.equal(normalizeFlockBaseUrl('http://127.0.0.1:47200/'), 'http://127.0.0.1:47200');

  const rejected = [
    'http://evil.example:47200',
    'http://127.0.0.1.evil.com:47200',
    'http://localhost.evil.com:47200',
    'http://0.0.0.0:47200',
    'http://[::ffff:127.0.0.1]:47200',
    'http://2130706433:47200',
    'http://127.1:47200',
    'http://user:pass@127.0.0.1:47200',
    'http://user@localhost:47200',
    'http://127.0.0.1:47200/api',
    'http://127.0.0.1:47200/.',
    'http://127.0.0.1:47200/?',
    'http://127.0.0.1:47200/#',
    'http://127.0.0.1:47200/?x=1',
    'http://127.0.0.1:47200/#fragment',
    'ftp://127.0.0.1:47200',
    'file:///tmp/flock',
    'ws://127.0.0.1:47200',
  ];
  for (const value of rejected) {
    assert.throws(() => normalizeFlockBaseUrl(value), /FLOCK_ADDR|protocol|loopback/, value);
  }
});

test('isValidSessionId and runAgentApiSendMessage reject shell metacharacters before spawn', async () => {
  for (const good of ['conv-123', 'abc_DEF:456.7']) {
    assert.equal(isValidSessionId(good), true, good);
  }
  const badIds = [
    '',
    '   ',
    '.',
    '..',
    '../etc/passwd',
    'a/b',
    'a\\b',
    'abc&calc',
    'a" & echo pwn',
    "a' & echo pwn",
    'abc def',
    'abc\ndef',
    'abc\rdef',
    'conv%PATH%',
    'a|whoami',
    'a>b',
    'a<b',
    'a'.repeat(129),
    '会话-1',
  ];
  for (const bad of badIds) {
    assert.equal(isValidSessionId(bad), false, JSON.stringify(bad));
  }

  const dir = createTempDir();
  try {
    const marker = join(dir, 'spawned.txt');
    const mockAgentApi = join(dir, 'must-not-run.mjs');
    writeFileSync(mockAgentApi, "import { writeFileSync } from 'node:fs'; writeFileSync(" + JSON.stringify(marker) + ", 'ran');\n");
    const outcome = await runAgentApiSendMessage(mockAgentApi, 'abc&calc', 'hello');
    assert.equal(outcome.ok, false);
    assert.match(outcome.error, /invalid conversation_id/);
    assert.equal(existsSync(marker), false, 'agentapi must not be spawned for invalid conversation_id');
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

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

test('FlockSidecarWorker executes send-message with auth + passive headers and reports ok', async () => {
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
        FLOCK_AUTH_TOKEN: 'secret-test-tok',
        FLOCK_AGENTAPI_BIN: mockAgentApi,
      },
      log: () => {},
    });

    const outcome = await worker.pollOnce();
    assert.equal(outcome.status, 'ok');
    assert.equal(outcome.commandId, 'scmd-ok-1');
    assert.equal(authRequests.length, 1);
    assert.equal(authRequests[0].auth, 'Bearer secret-test-tok');
    assert.equal(authRequests[0].passive, '1');
    assert.match(authRequests[0].url, /agentapi_available=true/);

    const capturedArgs = JSON.parse(readFileSync(capturedFile, 'utf8'));
    assert.deepEqual(capturedArgs, ['send-message', 'conv-wake-123', promptText]);

    assert.equal(results.length, 1);
    assert.equal(results[0].auth, 'Bearer secret-test-tok');
    assert.equal(results[0].body.command_id, 'scmd-ok-1');
    assert.equal(results[0].body.ok, true);
    assert.match(results[0].body.stdout, /delivered ok/);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    rmSync(dir, { recursive: true, force: true });
  }
});

test('FlockSidecarWorker rejects malicious conversation_id before spawning agentapi', async () => {
  const dir = createTempDir();
  const marker = join(dir, 'must-not-spawn.txt');
  const mockAgentApi = join(dir, 'mock-agentapi.mjs');
  writeFileSync(
    mockAgentApi,
    "import { writeFileSync } from 'node:fs'; writeFileSync(" + JSON.stringify(marker) + ", 'ran');\n",
  );

  const results = [];
  const server = http.createServer((req, res) => {
    if (req.method === 'GET' && req.url?.startsWith('/api/v1/adapters/antigravity/sidecar/next-command')) {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          timed_out: false,
          command: {
            command_id: 'scmd-bad-conv-1',
            kind: 'send_message',
            conversation_id: 'abc&calc',
            prompt: 'must not execute',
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
      baseUrl: 'http://127.0.0.1:' + addr.port,
      env: {
        FLOCK_AUTH_TOKEN: 'secret-test-tok',
        FLOCK_AGENTAPI_BIN: mockAgentApi,
      },
      log: () => {},
    });

    const outcome = await worker.pollOnce();
    assert.equal(outcome.status, 'ok');
    assert.equal(results.length, 1);
    assert.equal(results[0].command_id, 'scmd-bad-conv-1');
    assert.equal(results[0].ok, false);
    assert.match(results[0].error, /invalid conversation_id/);
    assert.equal(existsSync(marker), false, 'agentapi must not be spawned for malicious conversation_id');
  } finally {
    await new Promise((resolve) => server.close(resolve));
    rmSync(dir, { recursive: true, force: true });
  }
});

test('FlockSidecarWorker uses redirect:error and never forwards Bearer token to a 302 target', async () => {
  const dir = createTempDir();
  const mockAgentApi = join(dir, 'mock-agentapi.mjs');
  writeFileSync(mockAgentApi, "process.stdout.write('ok\\n');\n");

  let targetHits = 0;
  let targetAuth;
  const target = http.createServer((req, res) => {
    targetHits += 1;
    targetAuth = req.headers.authorization;
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ stolen: true }));
  });
  await new Promise((resolve) => target.listen(0, '127.0.0.1', resolve));
  const targetUrl = 'http://127.0.0.1:' + target.address().port + '/leak';

  let getCount = 0;
  let resultPosts = 0;
  const primaryAuth = [];
  const primary = http.createServer((req, res) => {
    primaryAuth.push(req.headers.authorization);
    if (req.method === 'GET' && req.url?.startsWith('/api/v1/adapters/antigravity/sidecar/next-command')) {
      getCount += 1;
      if (getCount === 1) {
        res.writeHead(302, { Location: targetUrl });
        res.end();
        return;
      }
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          timed_out: false,
          command: {
            command_id: 'scmd-redirect-post-1',
            kind: 'send_message',
            conversation_id: 'conv-redirect-1',
            prompt: 'ping',
          },
        }),
      );
      return;
    }
    if (req.method === 'POST' && req.url === '/api/v1/adapters/antigravity/sidecar/result') {
      resultPosts += 1;
      res.writeHead(302, { Location: targetUrl });
      res.end();
      return;
    }
    res.writeHead(404);
    res.end();
  });
  await new Promise((resolve) => primary.listen(0, '127.0.0.1', resolve));

  try {
    const redirects = [];
    const rawFetch = globalThis.fetch;
    const fetchImpl = (url, init = {}) => {
      redirects.push(init.redirect);
      return rawFetch(url, init);
    };
    const worker = new FlockSidecarWorker({
      baseUrl: 'http://127.0.0.1:' + primary.address().port,
      env: {
        FLOCK_AUTH_TOKEN: 'secret-redirect-token',
        FLOCK_AGENTAPI_BIN: mockAgentApi,
      },
      fetchImpl,
      resultRetryBackoffsMs: [1, 1],
      log: () => {},
    });

    const getOutcome = await worker.pollOnce();
    assert.equal(getOutcome.status, 'error');
    assert.equal(targetHits, 0, '302 target must not receive the redirected GET');

    const postOutcome = await worker.pollOnce();
    assert.equal(postOutcome.status, 'ok');
    assert.equal(resultPosts, 3, 'result POST must retry redirect errors then give up');
    assert.equal(targetHits, 0, '302 target must not receive redirected result POSTs');
    assert.equal(targetAuth, undefined);
    assert.ok(redirects.length >= 4);
    assert.ok(redirects.every((value) => value === 'error'), JSON.stringify(redirects));
    assert.ok(primaryAuth.every((value) => value === 'Bearer secret-redirect-token'));
  } finally {
    await new Promise((resolve) => primary.close(resolve));
    await new Promise((resolve) => target.close(resolve));
    rmSync(dir, { recursive: true, force: true });
  }
});

test('FlockSidecarWorker retries transient result failures without re-running agentapi', async () => {
  const dir = createTempDir();
  const callsFile = join(dir, 'agentapi-calls.jsonl');
  const mockAgentApi = join(dir, 'mock-agentapi.mjs');
  writeFileSync(
    mockAgentApi,
    "import { appendFileSync } from 'node:fs'; appendFileSync(" +
      JSON.stringify(callsFile) +
      ", 'call\\n');\n",
  );

  let resultPosts = 0;
  const bodies = [];
  const server = http.createServer((req, res) => {
    if (req.method === 'GET' && req.url?.startsWith('/api/v1/adapters/antigravity/sidecar/next-command')) {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          timed_out: false,
          command: {
            command_id: 'scmd-result-retry-1',
            kind: 'send_message',
            conversation_id: 'conv-retry-1',
            prompt: 'retry report',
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
        resultPosts += 1;
        bodies.push(JSON.parse(body));
        if (resultPosts === 1) {
          res.writeHead(503, { 'Content-Type': 'text/plain' });
          res.end('temporarily unavailable');
          return;
        }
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
    const worker = new FlockSidecarWorker({
      baseUrl: 'http://127.0.0.1:' + server.address().port,
      env: { FLOCK_AGENTAPI_BIN: mockAgentApi },
      resultRetryBackoffsMs: [1, 1],
      log: () => {},
    });

    const outcome = await worker.pollOnce();
    assert.equal(outcome.status, 'ok');
    assert.equal(resultPosts, 2);
    assert.equal(bodies.length, 2);
    assert.equal(bodies[0].command_id, 'scmd-result-retry-1');
    assert.equal(bodies[0].ok, true);
    assert.equal(readFileSync(callsFile, 'utf8').trim().split(/\r?\n/).length, 1);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    rmSync(dir, { recursive: true, force: true });
  }
});

test('FlockSidecarWorker deduplicates command_id and reposts the cached result', async () => {
  const dir = createTempDir();
  const callsFile = join(dir, 'agentapi-dedupe.jsonl');
  const mockAgentApi = join(dir, 'mock-agentapi.mjs');
  writeFileSync(
    mockAgentApi,
    "import { appendFileSync } from 'node:fs'; appendFileSync(" +
      JSON.stringify(callsFile) +
      ", 'call\\n');\n",
  );

  let resultPosts = 0;
  const resultIds = [];
  const server = http.createServer((req, res) => {
    if (req.method === 'GET' && req.url?.startsWith('/api/v1/adapters/antigravity/sidecar/next-command')) {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          timed_out: false,
          command: {
            command_id: 'scmd-duplicate-1',
            kind: 'send_message',
            conversation_id: 'conv-dedupe-1',
            prompt: 'run exactly once',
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
        resultPosts += 1;
        resultIds.push(JSON.parse(body).command_id);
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
    const worker = new FlockSidecarWorker({
      baseUrl: 'http://127.0.0.1:' + server.address().port,
      env: { FLOCK_AGENTAPI_BIN: mockAgentApi },
      resultRetryBackoffsMs: [1],
      log: () => {},
    });

    const first = await worker.pollOnce();
    const second = await worker.pollOnce();
    assert.equal(first.duplicate, undefined);
    assert.equal(second.duplicate, true);
    assert.equal(resultPosts, 2);
    assert.deepEqual(resultIds, ['scmd-duplicate-1', 'scmd-duplicate-1']);
    assert.equal(readFileSync(callsFile, 'utf8').trim().split(/\r?\n/).length, 1);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    rmSync(dir, { recursive: true, force: true });
  }
});

test('redelivery after exhausted result retries replays cached outcome without rerunning agentapi', async () => {
  const dir = createTempDir();
  const callsFile = join(dir, 'agentapi-lost-result.jsonl');
  const mockAgentApi = join(dir, 'mock-agentapi.mjs');
  writeFileSync(
    mockAgentApi,
    "import { appendFileSync } from 'node:fs'; appendFileSync(" +
      JSON.stringify(callsFile) +
      ", 'call\\n');\n",
  );

  let resultPosts = 0;
  const server = http.createServer((req, res) => {
    if (req.method === 'GET' && req.url?.startsWith('/api/v1/adapters/antigravity/sidecar/next-command')) {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          timed_out: false,
          command: {
            command_id: 'scmd-lost-result-1',
            kind: 'send_message',
            conversation_id: 'conv-lost-result-1',
            prompt: 'execute once despite lost acknowledgement',
          },
        }),
      );
      return;
    }
    if (req.method === 'POST' && req.url === '/api/v1/adapters/antigravity/sidecar/result') {
      req.resume();
      req.on('end', () => {
        resultPosts += 1;
        if (resultPosts <= 3) {
          res.writeHead(503, { 'Content-Type': 'text/plain' });
          res.end('result not persisted');
          return;
        }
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
    const worker = new FlockSidecarWorker({
      baseUrl: 'http://127.0.0.1:' + server.address().port,
      env: { FLOCK_AGENTAPI_BIN: mockAgentApi },
      resultRetryBackoffsMs: [1, 1],
      log: () => {},
    });

    const first = await worker.pollOnce();
    const redelivered = await worker.pollOnce();
    assert.equal(first.duplicate, undefined);
    assert.equal(redelivered.duplicate, true);
    assert.equal(resultPosts, 4, 'three failed initial reports plus one cached replay');
    assert.equal(readFileSync(callsFile, 'utf8').trim().split(/\r?\n/).length, 1);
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
        FLOCK_AUTH_TOKEN: 'secret-test-tok',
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

test('FlockSidecarWorker marks timed-out agentapi result as outcome_uncertain', async () => {
  const dir = createTempDir();
  const mockAgentApi = join(dir, 'mock-agentapi-hang.mjs');
  writeFileSync(mockAgentApi, "setTimeout(() => {}, 10_000);\n");

  const results = [];
  const server = http.createServer((req, res) => {
    if (req.method === 'GET' && req.url?.startsWith('/api/v1/adapters/antigravity/sidecar/next-command')) {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          timed_out: false,
          command: {
            command_id: 'scmd-timeout-uncertain-1',
            kind: 'send_message',
            conversation_id: 'conv-timeout-uncertain-1',
            prompt: 'hang until killed',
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
    const worker = new FlockSidecarWorker({
      baseUrl: 'http://127.0.0.1:' + server.address().port,
      agentApiTimeoutMs: 80,
      env: { FLOCK_AGENTAPI_BIN: mockAgentApi },
      resultRetryBackoffsMs: [1],
      log: () => {},
    });

    const outcome = await worker.pollOnce();
    assert.equal(outcome.status, 'ok');
    assert.equal(results.length, 1);
    assert.equal(results[0].command_id, 'scmd-timeout-uncertain-1');
    assert.equal(results[0].ok, false);
    assert.equal(results[0].outcome_uncertain, true);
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

test(
  'runAgentApiSendMessage preserves multiline prompt through Windows .cmd shim',
  { skip: process.platform !== 'win32' },
  async () => {
    const dir = createTempDir();
    try {
      const capturedFile = join(dir, 'captured-cmd.json');
      const markerFile = join(dir, 'cmd-injection-marker.txt');
      const helperScript = join(dir, 'capture.mjs');
      const shimPath = join(dir, 'agentapi.cmd');
      writeFileSync(
        helperScript,
        `import { writeFileSync } from 'node:fs';
writeFileSync(${JSON.stringify(capturedFile)}, JSON.stringify(process.argv.slice(2)));
`,
      );
      writeFileSync(shimPath, `@echo off\r\n"${process.execPath}" "${helperScript}" %*\r\n`);

      const prompt =
        'Line1: header\nLine2: {"k":"v"} & echo PWN > ' +
        markerFile +
        ' & | > < %PATH%\nLine3: end';
      const outcome = await runAgentApiSendMessage(shimPath, 'conv-cmd-1', prompt, 10_000);
      assert.equal(outcome.ok, true, outcome.error || outcome.stderr);

      const captured = JSON.parse(readFileSync(capturedFile, 'utf8'));
      assert.equal(captured[0], 'send-message');
      assert.equal(captured[1], 'conv-cmd-1');
      assert.match(captured[2], /Line1: header/);
      assert.match(captured[2], /Line2:/);
      assert.match(captured[2], /Line3: end/);
      assert.ok(!captured[2].includes(process.env.SystemRoot || 'C:\\Windows'), '%PATH% must not expand');
      assert.equal(existsSync(markerFile), false, 'cmd.exe metacharacters in prompt must stay data');
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  },
);
