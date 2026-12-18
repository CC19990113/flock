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
