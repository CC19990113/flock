import assert from 'node:assert/strict';
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import {
  FlockSidecarWorker,
  resolveAgentApiBinary,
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
