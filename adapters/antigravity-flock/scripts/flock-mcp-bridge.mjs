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
  if (explicit) {
    let url;
    try {
      url = new URL(explicit);
    } catch {
      // Let fetch report malformed URLs through the normal JSON-RPC error path.
      return explicit;
    }
    if (url.searchParams.get('peer')?.trim()) return explicit;
    url.searchParams.set('peer', peerId);
    return url.href;
  }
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
    let parsed;
    try { parsed = JSON.parse(payload); }
    catch { return false; }
    return onEvent(parsed);
  };

  for await (const chunk of response.body) {
    buffer += decoder.decode(chunk, { stream: true });
    let sepIdx;
    while ((sepIdx = buffer.search(/\r?\n\r?\n/)) !== -1) {
      const block = buffer.slice(0, sepIdx);
      const matchLen = buffer.slice(sepIdx).match(/^\r?\n\r?\n/)?.[0].length ?? 2;
      buffer = buffer.slice(sepIdx + matchLen);
      if (block.trim() && flushEventBlock(block)) return;
    }
  }
  buffer += decoder.decode();
  if (buffer.trim()) flushEventBlock(buffer);
}

async function readHttpJsonRpcMessages(response, onMessage) {
  const deliver = msg => Array.isArray(msg) ? msg.some(onMessage) : onMessage(msg);
  const ct = (response.headers.get('content-type') || '').toLowerCase();
  if (ct.includes('text/event-stream')) return consumeSseResponse(response, deliver);
  const text = (await response.text()).trim();
  if (text) deliver(JSON.parse(text));
}

function terminal(msg, id) {
  return msg?.jsonrpc === '2.0' && msg.id === id && !Object.hasOwn(msg, 'method') &&
    (Object.hasOwn(msg, 'result') !== Object.hasOwn(msg, 'error'));
}

function requestBudget(msg, normal) {
  if (msg.method !== 'tools/call' || msg.params?.name !== 'flock_wait_inbox') return normal;
  const seconds = msg.params.arguments?.timeout_secs;
  // Allow the Hub's default 300-second wait plus time to deliver the reply.
  if (!Number.isFinite(seconds)) return Math.max(normal, 300_000 + 15_000);
  const wait = Math.min(1800, Math.max(1, seconds));
  return Math.max(normal, wait * 1000 + 5000);
}

class HttpFailure extends Error {
  constructor(status) {
    super('Flock MCP HTTP ' + status);
    this.status = status;
  }
}

async function requireOk(response) {
  if (response.ok) return;
  await response.body?.cancel().catch(() => {});
  throw new HttpFailure(response.status);
}

export class FlockMcpBridge {
  #mcpUrl;
  #writeMessage;
  #sessionId;
  #lastInitialize;
  #needsHandshake = false;
  #requestTimeoutMs;
  #sawInitialized = false;
  #rehandshakePromise;
  #shutdownController = new AbortController();
  #inFlight = new Set();
  #closed = false;

  constructor(options = {}) {
    const peerId = options.peerId || DEFAULT_PEER_ID;
    this.#requestTimeoutMs = Number.isSafeInteger(options.requestTimeoutMs) &&
      options.requestTimeoutMs > 0 && options.requestTimeoutMs <= 2_147_483_647
      ? options.requestTimeoutMs : 120_000;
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

    return fetch(this.#mcpUrl, {
      method: 'POST',
      headers,
      body: JSON.stringify(body),
      signal,
    });
  }

  async #bounded(ms, run) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), ms);
    timer.unref?.();
    try {
      return await run(AbortSignal.any([this.#shutdownController.signal, controller.signal]));
    } finally {
      clearTimeout(timer);
    }
  }

  async #rehandshake() {
    if (this.#rehandshakePromise) return this.#rehandshakePromise;
    this.#needsHandshake = true;
    void this.#discardSession();
    this.#rehandshakePromise = this.#bounded(this.#requestTimeoutMs, async signal => {
      const init = this.#lastInitialize;
      const res = await this.#postRaw(init, signal);
      await requireOk(res);
      let accepted = false;
      await readHttpJsonRpcMessages(res, msg => {
        if (!terminal(msg, init.id)) return false;
        accepted = !!msg.result && typeof msg.result === 'object' && !Array.isArray(msg.result);
        return true;
      });
      if (!accepted) throw new Error('MCP initialization failed');
      this.#sessionId = res.headers.get('mcp-session-id')?.trim() || undefined;
      if (this.#sawInitialized) {
        const ack = await this.#postRaw({ jsonrpc: '2.0', method: 'notifications/initialized' }, signal);
        await requireOk(ack);
        await ack.body?.cancel().catch(() => {});
      }
      this.#needsHandshake = false;
    });
    try {
      await this.#rehandshakePromise;
    } catch (err) {
      void this.#discardSession();
      throw err;
    } finally {
      this.#rehandshakePromise = undefined;
    }
  }

  async #dispatch(msg) {
    const initializing = msg.method === 'initialize';
    const expectsReply = typeof msg.method === 'string' && msg.id != null;
    const id = expectsReply ? msg.id : undefined;
    let answered = false;
    let session;
    try {
      if (this.#rehandshakePromise) await this.#rehandshakePromise;
      if (initializing) {
        this.#lastInitialize = undefined;
        this.#needsHandshake = false;
        this.#sawInitialized = false;
        void this.#discardSession();
      } else if (this.#needsHandshake) {
        await this.#rehandshake();
      }
      await this.#bounded(requestBudget(msg, this.#requestTimeoutMs), async signal => {
        session = this.#sessionId;
        let res = await this.#postRaw(msg, signal);
        if (!initializing && this.#lastInitialize &&
            (res.status === 401 || (session && (res.status === 400 || res.status === 404)))) {
          await res.body?.cancel().catch(() => {});
          // A concurrent call may already have replaced the rejected session.
          if (this.#rehandshakePromise) await this.#rehandshakePromise;
          else if (this.#sessionId === session) await this.#rehandshake();
          session = this.#sessionId;
          res = await this.#postRaw(msg, signal);
        }
        await requireOk(res);
        if (!expectsReply) {
          await res.body?.cancel().catch(() => {});
          if (msg.method === 'notifications/initialized') this.#sawInitialized = true;
          return;
        }
        if (res.status === 202 || res.status === 204) {
          await res.body?.cancel().catch(() => {});
        } else {
          await readHttpJsonRpcMessages(res, out => {
            if (!terminal(out, id)) {
              if (out?.jsonrpc === '2.0' && typeof out.method === 'string') this.#writeMessage(out);
              return false;
            }
            if (initializing && out.result && typeof out.result === 'object' && !Array.isArray(out.result)) {
              this.#lastInitialize = msg;
              // A successful server is allowed to omit the session header.
              this.#sessionId = res.headers.get('mcp-session-id')?.trim() || undefined;
            }
            answered = true;
            this.#writeMessage(out);
            return true;
          });
        }
        if (!answered) {
          if (this.#lastInitialize && this.#sessionId === session) this.#needsHandshake = true;
          this.#writeError(id, -32002, 'Flock MCP stream closed before returning a response; retry the call.');
        }
      });
    } catch (err) {
      if (this.#closed || answered) return;
      if (msg.method === 'notifications/initialized' && this.#lastInitialize && this.#sessionId === session) {
        // A notification cannot carry an error back to the client. Replay the
        // entire handshake before sending the next request.
        this.#sawInitialized = true;
        this.#needsHandshake = true;
      }
      if (err instanceof HttpFailure) {
        this.#writeError(id, err.status === 401 ? -32001 : -32000, err.message);
        return;
      }
      if (this.#lastInitialize && this.#sessionId === session) this.#needsHandshake = true;
      const code = err?.cause?.code;
      const detail = ['ECONNREFUSED', 'ECONNRESET', 'ENOTFOUND', 'ETIMEDOUT'].includes(code)
        ? ' (' + code + ')' : '';
      const reason = err?.name === 'AbortError' ? 'request timed out' : 'fetch failed' + detail;
      this.#writeError(id, -32000, 'Flock MCP bridge error: ' + reason);
    }
  }

  async handleMessage(msg) {
    if (this.#closed || !msg || typeof msg !== 'object' || Array.isArray(msg)) return;
    const track = this.#dispatch(msg);
    this.#inFlight.add(track);
    try { await track; }
    finally { this.#inFlight.delete(track); }
  }

  async #discardSession() {
    const sessionId = this.#sessionId;
    if (!sessionId) return;
    // Detach before the first await so a new handshake can start immediately.
    this.#sessionId = undefined;
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), 500);
    try {
      const token = resolveAuthToken();
      const headers = { 'Mcp-Session-Id': sessionId };
      if (token) headers.Authorization = `Bearer ${token}`;
      const response = await fetch(this.#mcpUrl, { method: 'DELETE', headers, signal: ctrl.signal });
      await response.body?.cancel();
    } catch {
      // Best-effort cleanup.
    } finally {
      clearTimeout(timer);
    }
  }

  async close() {
    this.#closed = true;
    this.#shutdownController.abort();
    await Promise.allSettled(Array.from(this.#inFlight));
    await this.#discardSession();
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
      } catch {
        process.stderr.write('flock-mcp-bridge: invalid JSON input\n');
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
