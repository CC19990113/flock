#!/usr/bin/env node
/**
 * Stdio-to-Streamable-HTTP MCP bridge for Antigravity <-> Flock.
 *
 * Reads newline-delimited JSON-RPC messages from stdin, forwards them to
 * `http://127.0.0.1:47200/mcp?peer=antigravity` with a freshly read Bearer token
 * from `$FLOCK_AUTH_TOKEN` or `$FLOCK_HOME/auth.token` on every request, and
 * writes JSON-RPC responses back to stdout.
 *
 * If `auth.token` rotates or `flockd` restarts mid-session (HTTP 401 or stale
 * Mcp-Session-Id 400/404), the bridge re-reads `auth.token`, replays the cached
 * MCP `initialize` + `notifications/initialized` handshake, and retries once.
 */

import { readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';

const DEFAULT_ADDR = '127.0.0.1:47200';
const DEFAULT_PEER_ID = 'antigravity';

function parseArgs(argv) {
  let peerId = DEFAULT_PEER_ID;
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === '--peer' && typeof argv[i + 1] === 'string') {
      const val = argv[i + 1].trim();
      if (val) peerId = val;
      i += 1;
    }
  }
  return { peerId };
}

function resolveMcpUrl(peerId) {
  const explicit = process.env.FLOCK_MCP_URL?.trim();
  if (explicit) return explicit;
  const rawAddr = process.env.FLOCK_ADDR?.trim() || DEFAULT_ADDR;
  const base = /^https?:\/\//i.test(rawAddr) ? rawAddr : `http://${rawAddr}`;
  return `${base.replace(/\/+$/, '')}/mcp?peer=${encodeURIComponent(peerId)}`;
}

function resolveAuthToken() {
  const envTok = process.env.FLOCK_AUTH_TOKEN?.trim();
  if (envTok) return envTok;
  const flockHome = process.env.FLOCK_HOME?.trim() || join(homedir(), '.config', 'flock');
  const tokenPath = join(flockHome, 'auth.token');
  try {
    const tok = readFileSync(tokenPath, 'utf8').trim();
    return tok.length > 0 ? tok : undefined;
  } catch {
    return undefined;
  }
}

function writeStdoutMessage(msg) {
  process.stdout.write(`${JSON.stringify(msg)}\n`);
}

async function consumeSseResponse(response, onEvent) {
  if (!response.body) return;
  const decoder = new TextDecoder();
  let buffer = '';

  const flushEventBlock = (block) => {
    const dataLines = [];
    for (const rawLine of block.split(/\r?\n/)) {
      if (rawLine.startsWith('data:')) {
        dataLines.push(rawLine.slice(5).trimStart());
      }
    }
    if (dataLines.length === 0) return;
    const payload = dataLines.join('\n').trim();
    if (!payload || payload === '[DONE]') return;
    try {
      const parsed = JSON.parse(payload);
      onEvent(parsed);
    } catch {
      // Ignore non-JSON SSE keepalive comments or malformed chunks.
    }
  };

  for await (const chunk of response.body) {
    buffer += decoder.decode(chunk, { stream: true });
    let sepIdx;
    while ((sepIdx = buffer.search(/\r?\n\r?\n/)) !== -1) {
      const block = buffer.slice(0, sepIdx);
      const matchLen = buffer.slice(sepIdx).match(/^\r?\n\r?\n/)?.[0].length ?? 2;
      buffer = buffer.slice(sepIdx + matchLen);
      if (block.trim()) flushEventBlock(block);
    }
  }
  buffer += decoder.decode();
  if (buffer.trim()) flushEventBlock(buffer);
}

async function readHttpJsonRpcMessages(response, onMessage) {
  const ct = (response.headers.get('content-type') || '').toLowerCase();
  if (ct.includes('text/event-stream')) {
    await consumeSseResponse(response, (msg) => {
      if (Array.isArray(msg)) {
        for (const item of msg) onMessage(item);
      } else {
        onMessage(msg);
      }
    });
    return;
  }

  const text = (await response.text()).trim();
  if (!text) return;
  const parsed = JSON.parse(text);
  if (Array.isArray(parsed)) {
    for (const item of parsed) onMessage(item);
  } else {
    onMessage(parsed);
  }
}

export class FlockMcpBridge {
  #mcpUrl;
  #writeMessage;
  #sessionId;
  #lastInitialize;
  #sawInitialized = false;
  #rehandshakePromise;
  #shutdownController = new AbortController();
  #inFlight = new Set();
  #closed = false;

  constructor(options = {}) {
    const peerId = options.peerId || DEFAULT_PEER_ID;
    this.#mcpUrl = options.mcpUrl || resolveMcpUrl(peerId);
    this.#writeMessage = typeof options.writeMessage === 'function' ? options.writeMessage : writeStdoutMessage;
  }

  #writeError(id, code, message) {
    if (id === undefined || id === null) return;
    this.#writeMessage({
      jsonrpc: '2.0',
      id,
      error: { code, message },
    });
  }

  async #postRaw(body, signal) {
    const token = resolveAuthToken();
    const headers = {
      'Content-Type': 'application/json',
      Accept: 'application/json, text/event-stream',
    };
    if (token) {
      headers.Authorization = `Bearer ${token}`;
    }
    if (this.#sessionId) {
      headers['Mcp-Session-Id'] = this.#sessionId;
    }

    const res = await fetch(this.#mcpUrl, {
      method: 'POST',
      headers,
      body: JSON.stringify(body),
      signal,
    });

    const sid = res.headers.get('mcp-session-id');
    if (sid && sid.trim()) {
      this.#sessionId = sid.trim();
    }
    return res;
  }

  async #rehandshake() {
    if (this.#rehandshakePromise) {
      return await this.#rehandshakePromise;
    }
    this.#rehandshakePromise = (async () => {
      if (!this.#lastInitialize) {
        throw new Error('cannot re-initialize MCP session before initialize request');
      }
      this.#sessionId = undefined;
      const initRes = await this.#postRaw(this.#lastInitialize, this.#shutdownController.signal);
      if (!initRes.ok) {
        const text = await initRes.text().catch(() => '');
        throw new Error(`MCP re-initialize failed (${initRes.status}): ${text || initRes.statusText}`);
      }
      await readHttpJsonRpcMessages(initRes, () => {});

      if (this.#sawInitialized) {
        const notifRes = await this.#postRaw(
          { jsonrpc: '2.0', method: 'notifications/initialized' },
          this.#shutdownController.signal,
        );
        await notifRes.body?.cancel().catch(() => {});
      }
    })();

    try {
      await this.#rehandshakePromise;
    } finally {
      this.#rehandshakePromise = undefined;
    }
  }

  async handleMessage(msg) {
    if (!msg || typeof msg !== 'object') return;
    if (msg.method === 'initialize') {
      this.#lastInitialize = msg;
      this.#sessionId = undefined;
    } else if (msg.method === 'notifications/initialized') {
      this.#sawInitialized = true;
    }

    const reqId = msg.id;
    const track = new Promise((resolve) => {
      const run = async () => {
        try {
          if (this.#rehandshakePromise && msg.method !== 'initialize') {
            await this.#rehandshakePromise.catch(() => {});
          }
          if (!this.#sessionId && msg.method !== 'initialize' && Boolean(this.#lastInitialize)) {
            await this.#rehandshake();
          }

          let res = await this.#postRaw(msg, this.#shutdownController.signal);
          const shouldRecover =
            msg.method !== 'initialize' &&
            Boolean(this.#lastInitialize) &&
            (res.status === 401 || ((res.status === 400 || res.status === 404) && Boolean(this.#sessionId)));

          if (shouldRecover) {
            await res.body?.cancel().catch(() => {});
            await this.#rehandshake();
            res = await this.#postRaw(msg, this.#shutdownController.signal);
          }

          if (!res.ok) {
            const errBody = await res.text().catch(() => '');
            this.#writeError(
              reqId,
              res.status === 401 ? -32001 : -32000,
              `Flock MCP HTTP ${res.status} ${res.statusText}${errBody ? `: ${errBody}` : ''}`,
            );
            return;
          }

          if (res.status === 202 || res.status === 204) {
            await res.body?.cancel().catch(() => {});
            return;
          }

          const expectsResponse = reqId !== undefined && reqId !== null;
          let sawResponse = false;
          await readHttpJsonRpcMessages(res, (outMsg) => {
            if (
              expectsResponse &&
              outMsg &&
              typeof outMsg === 'object' &&
              outMsg.id === reqId &&
              ('result' in outMsg || 'error' in outMsg)
            ) {
              sawResponse = true;
            }
            this.#writeMessage(outMsg);
          });

          if (expectsResponse && !sawResponse) {
            this.#sessionId = undefined;
            this.#writeError(
              reqId,
              -32002,
              'Flock MCP stream closed before returning a response (flockd may have restarted or dropped the session); retry the call.',
            );
          }
        } catch (err) {
          if (this.#closed || this.#shutdownController.signal.aborted) return;
          if (err?.name !== 'AbortError') {
            this.#sessionId = undefined;
          }
          const baseReason = err instanceof Error ? err.message : String(err);
          const causeCode = err?.cause?.code;
          const causeMessage = err?.cause?.message;
          const causeDetail = causeCode || causeMessage;
          const reason = causeDetail ? `${baseReason} (${causeDetail})` : baseReason;
          this.#writeError(reqId, -32000, `Flock MCP bridge error: ${reason}`);
        } finally {
          resolve();
        }
      };
      void run();
    });

    this.#inFlight.add(track);
    try {
      await track;
    } finally {
      this.#inFlight.delete(track);
    }
  }

  async close() {
    this.#closed = true;
    this.#shutdownController.abort();
    await Promise.allSettled(Array.from(this.#inFlight));

    if (this.#sessionId) {
      const token = resolveAuthToken();
      const headers = { 'Mcp-Session-Id': this.#sessionId };
      if (token) headers.Authorization = `Bearer ${token}`;
      const ctrl = new AbortController();
      const timer = setTimeout(() => ctrl.abort(), 500);
      try {
        await fetch(this.#mcpUrl, { method: 'DELETE', headers, signal: ctrl.signal });
      } catch {
        // Best-effort cleanup.
      } finally {
        clearTimeout(timer);
      }
    }
  }
}

function main() {
  const { peerId } = parseArgs(process.argv.slice(2));
  const bridge = new FlockMcpBridge({ peerId });

  let lineBuf = '';
  process.stdin.setEncoding('utf8');
  process.stdin.on('data', (chunk) => {
    lineBuf += chunk;
    let nl;
    while ((nl = lineBuf.indexOf('\n')) !== -1) {
      const line = lineBuf.slice(0, nl).trim();
      lineBuf = lineBuf.slice(nl + 1);
      if (!line) continue;
      try {
        const msg = JSON.parse(line);
        void bridge.handleMessage(msg);
      } catch (err) {
        process.stderr.write(`flock-mcp-bridge: invalid JSON input: ${err}\n`);
      }
    }
  });

  const shutdown = () => {
    void bridge.close().finally(() => {
      process.exit(0);
    });
  };
  process.stdin.on('end', () => {
    const tail = lineBuf.trim();
    if (tail) {
      try {
        const msg = JSON.parse(tail);
        void bridge.handleMessage(msg).finally(shutdown);
        return;
      } catch {
        // Ignore trailing partial input.
      }
    }
    shutdown();
  });
  process.on('SIGINT', shutdown);
  process.on('SIGTERM', shutdown);
}

const isEntrypoint =
  typeof process.argv[1] === 'string' &&
  import.meta.url.endsWith(process.argv[1].replace(/\\/g, '/').split('/').pop() || '');
if (isEntrypoint) {
  main();
}
