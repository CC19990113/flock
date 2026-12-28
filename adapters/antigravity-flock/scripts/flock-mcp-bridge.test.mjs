import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import { FlockMcpBridge } from './flock-mcp-bridge.mjs';

function startMockServer(handler) {
  return new Promise((resolve) => {
    const server = http.createServer(handler);
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address();
      resolve({
        server,
        url: `http://127.0.0.1:${addr.port}/mcp?peer=antigravity`,
        close: () => {
          server.closeAllConnections?.();
          return new Promise((done) => server.close(done));
        },
      });
    });
  });
}

function readJsonBody(req) {
  return new Promise((resolve) => {
    let body = '';
    req.setEncoding('utf8');
    req.on('data', (c) => {
      body += c;
    });
    req.on('end', () => resolve(body ? JSON.parse(body) : null));
  });
}

test('FlockMcpBridge emits -32002 on premature SSE EOF and re-handshakes on retry', async () => {
  let sessionSeq = 0;
  let callAttempts = 0;
  const seenSessions = [];

  const mock = await startMockServer(async (req, res) => {
    if (req.method === 'DELETE') {
      res.writeHead(204).end();
      return;
    }
    const msg = await readJsonBody(req);
    const reqSid = req.headers['mcp-session-id'];
    if (msg.method === 'initialize') {
      sessionSeq += 1;
      res.writeHead(200, {
        'Content-Type': 'text/event-stream',
        'Mcp-Session-Id': `sid-${sessionSeq}`,
      });
      res.end(
        `data: ${JSON.stringify({
          jsonrpc: '2.0',
          id: msg.id,
          result: { protocolVersion: '2025-03-26', capabilities: {} },
        })}\n\n`,
      );
      return;
    }
    if (msg.method === 'notifications/initialized') {
      res.writeHead(202).end();
      return;
    }

    if (!reqSid) {
      res.writeHead(400).end('Missing Mcp-Session-Id');
      return;
    }
    seenSessions.push(reqSid);
    callAttempts += 1;
    res.writeHead(200, {
      'Content-Type': 'text/event-stream',
      'Mcp-Session-Id': reqSid,
    });
    if (callAttempts === 1) {
      // Simulate rmcp idle-kill / daemon restart: priming event + keepalive, then clean EOF without result!
      res.write('data: \nid: 0/0\nretry: 3000\n\n');
      res.write(':\n\n');
      res.end();
      return;
    }

    res.end(
      `data: ${JSON.stringify({
        jsonrpc: '2.0',
        id: msg.id,
        result: { content: [{ type: 'text', text: '{"timed_out":false,"messages":[]}' }] },
      })}\n\n`,
    );
  });

  const emitted = [];
  const bridge = new FlockMcpBridge({
    mcpUrl: mock.url,
    writeMessage: (m) => emitted.push(m),
  });

  try {
    await bridge.handleMessage({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} });
    await bridge.handleMessage({ jsonrpc: '2.0', method: 'notifications/initialized' });
    await bridge.handleMessage({
      jsonrpc: '2.0',
      id: 2,
      method: 'tools/call',
      params: { name: 'flock_wait_inbox', arguments: { session_id: 's1', timeout_secs: 5 } },
    });

    const err2 = emitted.find((m) => m.id === 2);
    assert.ok(err2, 'must emit an error response for reqId=2 instead of hanging forever');
    assert.equal(err2.error.code, -32002);
    assert.match(err2.error.message, /stream closed before returning a response/i);

    // Retry must succeed cleanly once caller re-invokes the tool
    await bridge.handleMessage({
      jsonrpc: '2.0',
      id: 3,
      method: 'tools/call',
      params: { name: 'flock_wait_inbox', arguments: { session_id: 's1', timeout_secs: 5 } },
    });
    const ok3 = emitted.find((m) => m.id === 3);
    assert.ok(ok3?.result, 'retry after EOF must succeed');
    assert.deepEqual(seenSessions, ['sid-1', 'sid-2']);
  } finally {
    await bridge.close();
    await mock.close();
  }
});

test('FlockMcpBridge emits exactly one result on normal SSE response and zero on 202 notification', async () => {
  const mock = await startMockServer(async (req, res) => {
    if (req.method === 'DELETE') {
      res.writeHead(204).end();
      return;
    }
    const msg = await readJsonBody(req);
    if (msg.method === 'initialize') {
      res.writeHead(200, { 'Content-Type': 'application/json', 'Mcp-Session-Id': 'sid-ok' });
      res.end(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { ok: true } }));
      return;
    }
    if (msg.method === 'notifications/initialized') {
      res.writeHead(202).end();
      return;
    }
    res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Mcp-Session-Id': 'sid-ok' });
    res.write('data: \nid: 0/0\nretry: 3000\n\n');
    res.write(':\n\n');
    res.end(
      `data: ${JSON.stringify({
        jsonrpc: '2.0',
        id: msg.id,
        result: { content: [{ type: 'text', text: 'ok' }] },
      })}\n\n`,
    );
  });

  const emitted = [];
  const bridge = new FlockMcpBridge({
    mcpUrl: mock.url,
    writeMessage: (m) => emitted.push(m),
  });

  try {
    await bridge.handleMessage({ jsonrpc: '2.0', id: 10, method: 'initialize', params: {} });
    await bridge.handleMessage({ jsonrpc: '2.0', method: 'notifications/initialized' });
    await bridge.handleMessage({
      jsonrpc: '2.0',
      id: 11,
      method: 'tools/call',
      params: { name: 'flock_roster', arguments: {} },
    });

    const id11Msgs = emitted.filter((m) => m.id === 11);
    assert.equal(id11Msgs.length, 1);
    assert.ok(id11Msgs[0].result);
    assert.equal(emitted.filter((m) => m.error).length, 0);
  } finally {
    await bridge.close();
    await mock.close();
  }
});

test('FlockMcpBridge includes underlying cause code when connection fails', async () => {
  const probe = await startMockServer((_req, res) => res.end());
  const closedUrl = probe.url;
  await probe.close();

  const emitted = [];
  const bridge = new FlockMcpBridge({
    mcpUrl: closedUrl,
    writeMessage: (m) => emitted.push(m),
  });

  try {
    await bridge.handleMessage({ jsonrpc: '2.0', id: 99, method: 'initialize', params: {} });
    const err = emitted.find((m) => m.id === 99)?.error;
    assert.ok(err);
    assert.equal(err.code, -32000);
    assert.match(err.message, /ECONNREFUSED|fetch failed/i);
  } finally {
    await bridge.close();
  }
});

const initialize = { jsonrpc: '2.0', id: 1, method: 'initialize', params: {} };
const initialized = { jsonrpc: '2.0', method: 'notifications/initialized' };
const request = { jsonrpc: '2.0', id: 2, method: 'tools/list' };
const success = id => ({ jsonrpc: '2.0', id, result: {} });

async function exercise(t, handle, options = {}) {
  const mock = await startMockServer(async (req, res) => {
    if (req.method === 'DELETE') return res.writeHead(204).end();
    await handle(await readJsonBody(req), res, req);
  });
  const emitted = [];
  const bridge = new FlockMcpBridge({
    mcpUrl: mock.url, writeMessage: message => emitted.push(message), ...options,
  });
  t.after(async () => { await bridge.close(); await mock.close(); });
  return { bridge, emitted };
}

test('FLOCK_MCP_URL fills in missing or blank peers and preserves explicit routing', async t => {
  const previous = process.env.FLOCK_MCP_URL;
  const queries = [];
  const mock = await startMockServer(async (req, res) => {
    queries.push([...new URL(req.url, mock.url).searchParams]);
    const msg = await readJsonBody(req);
    res.end(JSON.stringify(success(msg.id)));
  });
  t.after(async () => {
    if (previous === undefined) delete process.env.FLOCK_MCP_URL;
    else process.env.FLOCK_MCP_URL = previous;
    await mock.close();
  });

  const endpoint = mock.url.split('?')[0];
  const peerId = 'worker+1&2';
  for (const url of [
    endpoint, endpoint + '?route=a#fragment', endpoint + '?peer=', endpoint + '?peer=%20', mock.url,
  ]) {
    process.env.FLOCK_MCP_URL = url;
    const bridge = new FlockMcpBridge({ peerId, writeMessage: () => {} });
    await bridge.handleMessage(request);
    await bridge.close();
  }
  assert.deepEqual(queries, [
    [['peer', peerId]],
    [['route', 'a'], ['peer', peerId]],
    [['peer', peerId]],
    [['peer', peerId]],
    [['peer', 'antigravity']],
  ]);
});

test('empty request replies produce errors while notifications and client responses stay silent', async t => {
  const { bridge, emitted } = await exercise(t, (msg, res) => res.writeHead(msg.id === 0 ? 204 : 202).end());
  for (const msg of [request, { ...request, id: 0 }, initialized, success(7)]) await bridge.handleMessage(msg);
  assert.deepEqual(emitted.map(m => [m.id, m.error.code]), [[2, -32002], [0, -32002]]);
});

test('SSE delivers one terminal frame even if it is repeated or the stream later fails', async t => {
  const { bridge, emitted } = await exercise(t, (msg, res) => {
    res.writeHead(200, { 'Content-Type': 'text/event-stream' });
    const frame = 'data: ' + JSON.stringify(success(msg.id)) + '\n\n';
    res.write(frame + frame);
    setTimeout(() => res.destroy(), 50);
  });
  await bridge.handleMessage(request);
  assert.deepEqual(emitted, [success(2)]);
});

test('stateless initialization is not replayed before each POST', async t => {
  const calls = [];
  const { bridge } = await exercise(t, (msg, res) => {
    calls.push(msg.method);
    if (msg.id === undefined) return res.writeHead(202).end();
    res.end(JSON.stringify(success(msg.id)));
  });
  for (const msg of [initialize, initialized, request]) await bridge.handleMessage(msg);
  assert.deepEqual(calls, ['initialize', 'notifications/initialized', 'tools/list']);
});

for (const failedStep of ['initialize', 'notifications/initialized']) {
  test('failed recovery stops before retrying the call at ' + failedStep, async t => {
    let count = 0, attempts = 0;
    const { bridge, emitted } = await exercise(t, (msg, res) => {
      if (msg.method === 'initialize') {
        count++;
        res.setHeader('Mcp-Session-Id', 'session-' + count);
        if (count > 1 && failedStep === msg.method) {
          return res.end(JSON.stringify({ id: msg.id, jsonrpc: '2.0', error: { code: -32603, message: 'private' } }));
        }
        return res.end(JSON.stringify(success(msg.id)));
      }
      if (msg.method === 'notifications/initialized') {
        return count > 1 && failedStep === msg.method
          ? res.writeHead(503, 'private').end('private') : res.writeHead(202).end();
      }
      attempts++;
      res.writeHead(404).end();
    });
    for (const msg of [initialize, initialized, request]) await bridge.handleMessage(msg);
    assert.equal(attempts, 1);
    assert.ok(emitted[1].error);
    assert.doesNotMatch(emitted[1].error.message, /private/);
  });
}

test('HTTP errors do not include response text or status descriptions', async t => {
  const { bridge, emitted } = await exercise(t, (_, res) => res.writeHead(503, 'private').end('private'));
  await bridge.handleMessage(request);
  assert.equal(emitted[0].error.message, 'Flock MCP HTTP 503');
});

test('flock_wait_inbox without timeout_secs has at least 315 seconds to respond', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  t.mock.method(globalThis, 'fetch', async (_url, { signal }) => {
    t.mock.timers.tick(314_999);
    signal.throwIfAborted();
    return Response.json(success(2));
  });
  const emitted = [];
  const bridge = new FlockMcpBridge({ writeMessage: msg => emitted.push(msg) });
  t.after(() => bridge.close());

  await bridge.handleMessage({ ...request, method: 'tools/call',
    params: { name: 'flock_wait_inbox', arguments: { session_id: 's1' } } });
  assert.deepEqual(emitted, [success(2)]);
});

test('request deadline covers response reads and allows inbox waits extra time', async t => {
  const { bridge, emitted } = await exercise(t, (msg, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.flushHeaders();
    setTimeout(() => res.end(JSON.stringify(success(msg.id))), 300);
  }, { requestTimeoutMs: 120 });
  await bridge.handleMessage(request);
  await bridge.handleMessage({ ...request, id: 3, method: 'tools/call',
    params: { name: 'flock_wait_inbox', arguments: { timeout_secs: 1 } } });
  assert.match(emitted[0].error.message, /timed out/);
  assert.deepEqual(emitted[1], success(3));
});

test('after a timeout, a slow DELETE of the old session does not delay reinitialization', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const calls = [];
  let sessionSeq = 0;
  let cleanupSignal;
  t.mock.method(globalThis, 'fetch', async (_url, { method, headers, body, signal }) => {
    const sid = headers['Mcp-Session-Id'];
    if (method === 'DELETE') {
      calls.push([method, sid]);
      if (sid === 'sid-1') {
        cleanupSignal = signal;
        return new Promise((_, reject) => {
          signal.addEventListener('abort', () => reject(signal.reason), { once: true });
        });
      }
      return new Response(null, { status: 204 });
    }
    const msg = JSON.parse(body);
    calls.push([msg.method, sid]);
    if (msg.method === 'initialize') {
      return Response.json(success(msg.id), { headers: { 'Mcp-Session-Id': 'sid-' + ++sessionSeq } });
    }
    if (sid === 'sid-1') {
      t.mock.timers.tick(120_000);
      signal.throwIfAborted();
    }
    return Response.json(success(msg.id));
  });
  const emitted = [];
  const bridge = new FlockMcpBridge({ writeMessage: msg => emitted.push(msg) });
  t.after(() => bridge.close());

  await bridge.handleMessage(initialize);
  await bridge.handleMessage(request);
  assert.match(emitted[1].error.message, /timed out/);
  await bridge.handleMessage({ ...request, id: 3 });
  assert.deepEqual(emitted[2], success(3));
  assert.deepEqual(calls, [
    ['initialize', undefined], ['tools/list', 'sid-1'], ['DELETE', 'sid-1'],
    ['initialize', undefined], ['tools/list', 'sid-2'],
  ]);
  assert.equal(cleanupSignal.aborted, false);
  t.mock.timers.tick(500);
  assert.equal(cleanupSignal.aborted, true);
});

test('a rejected initialized notification is recovered before forwarding a tool', async t => {
  const calls = [];
  const { bridge, emitted } = await exercise(t, (msg, res) => {
    calls.push(msg.method);
    if (msg.method === initialized.method) return res.writeHead(calls.length === 2 ? 503 : 202).end();
    res.end(JSON.stringify(success(msg.id)));
  });
  for (const msg of [initialize, initialized, request]) await bridge.handleMessage(msg);
  assert.deepEqual(calls, ['initialize', initialized.method, 'initialize', initialized.method, 'tools/list']);
  assert.deepEqual(emitted, [success(1), success(2)]);
});
