#!/usr/bin/env node
/**
 * Antigravity Desktop plugin sidecar bridge for Flock (`flock-wake`).
 *
 * Long-polls `GET /api/v1/adapters/antigravity/sidecar/next-command` with
 * `x-flock-passive: 1` (never blocks Flock deep-sleep hibernation), executes
 * Antigravity's official `agentapi send-message <conversation_id> <prompt>`
 * command to wake idle existing Desktop conversations, and reports completion
 * via `POST /api/v1/adapters/antigravity/sidecar/result`.
 */

import { execFile } from 'node:child_process';
import { accessSync, constants as fsConstants, readFileSync, statSync } from 'node:fs';
import { isIP } from 'node:net';
import { homedir } from 'node:os';
import { delimiter, extname, join } from 'node:path';
import { pathToFileURL } from 'node:url';

const DEFAULT_ADDR = '127.0.0.1:47200';
const DEFAULT_POLL_TIMEOUT_SECS = 60;
const FETCH_TIMEOUT_SLACK_MS = 10_000;
// Keep the total below the bridge's dispatch timeout even if every POST stalls.
const RESULT_TIMEOUT_MS = 5_000;
const RESULT_BACKOFF_MS = [250, 750];
const MAX_COMPLETED_COMMANDS = 256;
const AGENTAPI_TIMEOUT_MS = 15_000;
const MAX_OUTPUT_CHARS = 2048;
const MAX_CMD_ARG_CHARS = 6000;
const NO_AGENTAPI_RETRY_MS = 60_000;
const BACKOFF_SCHEDULE_MS = [1_000, 2_000, 4_000, 8_000, 15_000];
const IS_WIN = process.platform === 'win32';

function truncate(text, maxChars = MAX_OUTPUT_CHARS) {
  if (typeof text !== 'string') return '';
  if (text.length <= maxChars) return text;
  return `${text.slice(0, maxChars)}...(truncated)`;
}

function isExecutableFile(filePath) {
  if (!filePath) return false;
  try {
    const stat = statSync(filePath);
    if (!stat.isFile()) return false;
    accessSync(filePath, IS_WIN ? fsConstants.F_OK : fsConstants.X_OK);
    return true;
  } catch {
    return false;
  }
}

export function resolveFlockBaseUrl(env = process.env) {
  const raw = env.FLOCK_ADDR ?? DEFAULT_ADDR;
  // Check the authority before URL parsing can normalize paths, whitespace or
  // non-decimal IPv4 forms. No URL suffix or userinfo is accepted.
  const match = typeof raw === 'string' &&
    /^(?:(https?):\/\/)?(localhost|\[::1\]|[0-9.]+)(?::([0-9]{1,5}))?$/i.exec(raw);
  if (!match) throw new Error('FLOCK_ADDR must be a loopback HTTP(S) authority');
  const [, protocol = 'http', host, port] = match;
  if (!(host.toLowerCase() === 'localhost' || host === '[::1]' ||
        (isIP(host) === 4 && host.startsWith('127.'))) ||
      (port && (Number(port) < 1 || Number(port) > 65535))) {
    throw new Error('Invalid loopback host or port in FLOCK_ADDR');
  }
  return new URL(protocol + '://' + host + (port ? ':' + port : '')).origin;
}

export function validSessionId(id) {
  return typeof id === 'string' && /^[A-Za-z0-9._:-]{1,128}$/.test(id) &&
    id !== '.' && !id.includes('..');
}

export function resolveAuthToken(env = process.env) {
  const envTok = env.FLOCK_AUTH_TOKEN?.trim();
  if (envTok) return envTok;
  const flockHome = env.FLOCK_HOME?.trim() || join(homedir(), '.config', 'flock');
  const tokenPath = join(flockHome, 'auth.token');
  try {
    const tok = readFileSync(tokenPath, 'utf8').trim();
    return tok.length > 0 ? tok : undefined;
  } catch {
    return undefined;
  }
}

export function resolveAgentApiBinary(env = process.env) {
  const override = env.FLOCK_AGENTAPI_BIN?.trim();
  if (override) {
    return isExecutableFile(override) ? override : null;
  }
  const pathValue = env.PATH || env.Path || '';
  const pathDirs = pathValue.split(delimiter).filter(Boolean);
  const candidates = IS_WIN
    ? ['agentapi.exe', 'agentapi.mjs', 'agentapi.js', 'agentapi.cmd', 'agentapi.bat', 'agentapi']
    : ['agentapi'];

  for (const dir of pathDirs) {
    for (const name of candidates) {
      const candidate = join(dir, name);
      if (isExecutableFile(candidate)) {
        return candidate;
      }
    }
  }
  return null;
}

/**
 * Sanitizes a prompt passed through a Windows `.cmd`/`.bat` shim via `cmd.exe /d /c`.
 * Prevents newline truncation, quote breakout (`&`, `|`, `>`, `<`, `(`, `)`), and
 * `%VAR%` environment expansion. Non-batch binaries receive the prompt unmodified.
 */
export function sanitizeCmdBatchArg(text, maxChars = MAX_CMD_ARG_CHARS) {
  let sanitized = String(text ?? '')
    .replace(/(?:\r\n|\r|\n)+/g, '  ')
    .replace(/"/g, "'")
    .replace(/%/g, '％');
  if (sanitized.length > maxChars) {
    sanitized = `${sanitized.slice(0, maxChars)} ... (truncated for Windows .cmd limit; call flock_room_history to read full message)`;
  }
  return sanitized;
}

export function runAgentApiSendMessage(
  binPath,
  conversationId,
  prompt,
  timeoutMs = AGENTAPI_TIMEOUT_MS,
  signal,
) {
  return new Promise((resolve) => {
    if (!validSessionId(conversationId)) {
      resolve({ ok: false, error: 'Invalid conversation_id', stdout: '', stderr: '' });
      return;
    }
    const ext = extname(binPath).toLowerCase();
    let command = binPath;
    let args = ['send-message', conversationId, prompt];
    let verbatim = false;

    if (ext === '.mjs' || ext === '.js') {
      command = process.execPath;
      args = [binPath, 'send-message', conversationId, prompt];
    } else if (IS_WIN && (ext === '.cmd' || ext === '.bat')) {
      command = process.env.ComSpec || 'cmd.exe';
      if (/["%\r\n]/.test(binPath)) {
        resolve({ ok: false, error: 'Invalid batch path', stdout: '', stderr: '' });
        return;
      }
      // Quote even a one-word prompt. Node's normal argv quoting is for C
      // runtimes and leaves cmd metacharacters in unspaced arguments exposed.
      const line = '""' + binPath + '" send-message "' + conversationId + '" "' +
        sanitizeCmdBatchArg(prompt) + '""';
      args = ['/d', '/v:off', '/s', '/c', line];
      verbatim = true;
    }

    const cancelled = { ok: false, uncertain: true, error: 'agentapi cancelled', stdout: '', stderr: '' };
    if (signal?.aborted) return resolve(cancelled);
    let settled = false;
    function finish(outcome) {
      if (settled) return;
      settled = true;
      clearTimeout(deadline);
      signal?.removeEventListener('abort', onAbort);
      resolve(outcome);
    }
    function stop(outcome) {
      if (settled) return;
      if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
      // Descendants of a batch wrapper may still hold its pipes open.
      child.stdin?.destroy();
      child.stdout?.destroy();
      child.stderr?.destroy();
      finish(outcome);
    }
    const onAbort = () => stop(cancelled);
    const child = execFile(
      command,
      args,
      {
        shell: false,
        windowsVerbatimArguments: verbatim,
        killSignal: 'SIGKILL',
        windowsHide: true,
        maxBuffer: 4 * 1024 * 1024,
      },
      (error, stdout, stderr) => {
        if (settled) return;
        const out = truncate(stdout || '');
        const errOut = truncate(stderr || '');
        if (error) {
          const msg = errOut.trim() || error.message || 'agentapi send-message failed';
          finish({
            ok: false,
            uncertain: Boolean(error.killed || error.signal || error.code === 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER'),
            error: truncate(msg),
            stdout: out,
            stderr: errOut,
          });
          return;
        }
        finish({
          ok: true,
          error: null,
          stdout: out,
          stderr: errOut,
        });
      },
    );
    const deadline = setTimeout(() => stop({ ...cancelled, error: 'agentapi deadline expired' }), timeoutMs);
    deadline.unref();
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

function sleep(ms, signal) {
  return new Promise((resolve) => {
    if (signal?.aborted) {
      resolve();
      return;
    }
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      resolve();
    };
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

export class FlockSidecarWorker {
  #env;
  #baseUrl;
  #pollTimeoutSecs;
  #agentApiTimeoutMs;
  #fetchImpl;
  #log;
  #backoffIdx = 0;
  #running = new Map();
  #completed = new Map();

  constructor(options = {}) {
    this.#env = options.env || process.env;
    this.#baseUrl = resolveFlockBaseUrl({ FLOCK_ADDR: options.baseUrl ?? this.#env.FLOCK_ADDR });
    this.#pollTimeoutSecs = options.pollTimeoutSecs ?? DEFAULT_POLL_TIMEOUT_SECS;
    this.#agentApiTimeoutMs = Math.min(
      Math.max(1, Number(options.agentApiTimeoutMs) || AGENTAPI_TIMEOUT_MS), AGENTAPI_TIMEOUT_MS,
    );
    this.#fetchImpl = options.fetchImpl || globalThis.fetch;
    this.#log = options.log || ((msg) => process.stderr.write(`flock-sidecar: ${msg}\n`));
  }

  #buildHeaders(extra = {}) {
    const headers = { ...extra };
    const token = resolveAuthToken(this.#env);
    if (token) {
      headers.Authorization = `Bearer ${token}`;
    }
    return headers;
  }

  #nextBackoffMs() {
    const ms = BACKOFF_SCHEDULE_MS[Math.min(this.#backoffIdx, BACKOFF_SCHEDULE_MS.length - 1)];
    this.#backoffIdx = Math.min(this.#backoffIdx + 1, BACKOFF_SCHEDULE_MS.length - 1);
    return ms;
  }

  #resetBackoff() {
    this.#backoffIdx = 0;
  }

  async #postResult(payload, signal) {
    const url = `${this.#baseUrl}/api/v1/adapters/antigravity/sidecar/result`;
    for (let attempt = 0; ; attempt++) {
      signal?.throwIfAborted();
      let retryable = true;
      try {
        const res = await this.#fetchImpl(url, {
          method: 'POST',
          redirect: 'error',
          headers: this.#buildHeaders({ 'Content-Type': 'application/json' }),
          body: JSON.stringify(payload),
          signal: signal
            ? AbortSignal.any([signal, AbortSignal.timeout(RESULT_TIMEOUT_MS)])
            : AbortSignal.timeout(RESULT_TIMEOUT_MS),
        });
        await res.body?.cancel();
        if (res.ok) return;
        retryable = res.status >= 500 || res.status === 429 || res.status === 408;
        throw new Error('HTTP ' + res.status);
      } catch (err) {
        if (signal?.aborted || !retryable || attempt >= RESULT_BACKOFF_MS.length) throw err;
        await sleep(RESULT_BACKOFF_MS[attempt], signal);
      }
    }
  }

  async #executeOnce(cmd, bin, signal) {
    const id = cmd.command_id;
    if (this.#completed.has(id)) return this.#completed.get(id);
    if (this.#running.has(id)) return this.#running.get(id);

    const execution = (async () => {
      if (cmd.kind !== 'send_message' || !validSessionId(cmd.conversation_id) ||
          (cmd.session_id !== undefined && !validSessionId(cmd.session_id))) {
        return { ok: false, error: 'Invalid sidecar command or session ID', stdout: '', stderr: '' };
      }
      try {
        return await runAgentApiSendMessage(bin, cmd.conversation_id,
          String(cmd.prompt ?? ''), this.#agentApiTimeoutMs, signal);
      } catch {
        return { ok: false, error: 'Unable to launch agentapi', stdout: '', stderr: '' };
      }
    })();
    this.#running.set(id, execution);
    const result = await execution;
    this.#running.delete(id);
    this.#completed.set(id, result);
    if (this.#completed.size > MAX_COMPLETED_COMMANDS) {
      this.#completed.delete(this.#completed.keys().next().value);
    }
    return result;
  }

  /**
   * Executes one long-poll cycle. Returns `{ status: 'ok' | 'no_agentapi' | 'error', backoffMs, commandId? }`.
   */
  async pollOnce(signal) {
    const aborted = { status: 'aborted', backoffMs: 0 };
    if (signal?.aborted) return aborted;
    const agentApiBin = resolveAgentApiBinary(this.#env);
    if (!agentApiBin) {
      return { status: 'no_agentapi', backoffMs: NO_AGENTAPI_RETRY_MS };
    }

    const url = `${this.#baseUrl}/api/v1/adapters/antigravity/sidecar/next-command?timeout_secs=${encodeURIComponent(String(this.#pollTimeoutSecs))}&agentapi_available=true`;
    const timeoutMs = this.#pollTimeoutSecs * 1000 + FETCH_TIMEOUT_SLACK_MS;
    const reqSignal = signal
      ? AbortSignal.any([signal, AbortSignal.timeout(timeoutMs)])
      : AbortSignal.timeout(timeoutMs);

    let res;
    try {
      res = await this.#fetchImpl(url, {
        method: 'GET',
        redirect: 'error',
        headers: this.#buildHeaders({ 'x-flock-passive': '1' }),
        signal: reqSignal,
      });
    } catch (err) {
      if (signal?.aborted) {
        return { status: 'aborted', backoffMs: 0 };
      }
      return {
        status: 'error',
        backoffMs: this.#nextBackoffMs(),
        error: err?.message || String(err),
      };
    }

    if (!res.ok) {
      await res.body?.cancel().catch(() => {});
      if (signal?.aborted) return aborted;
      return {
        status: 'error',
        backoffMs: this.#nextBackoffMs(),
        error: `HTTP ${res.status}`,
      };
    }

    let data;
    try {
      data = await res.json();
    } catch {
      if (signal?.aborted) return aborted;
      return { status: 'error', backoffMs: this.#nextBackoffMs(), error: 'invalid JSON' };
    }
    if (signal?.aborted) return aborted;
    const cmd = data?.command;
    if (cmd == null && data?.timed_out === true) {
      this.#resetBackoff();
      return { status: 'ok', backoffMs: 500 };
    }
    if (!validSessionId(cmd?.command_id)) {
      return { status: 'error', backoffMs: this.#nextBackoffMs(), error: 'Invalid command_id' };
    }
    const outcome = await this.#executeOnce(cmd, agentApiBin, signal);
    if (signal?.aborted) return aborted;
    try {
      await this.#postResult({ command_id: cmd.command_id, ...outcome }, signal);
    } catch (err) {
      if (signal?.aborted) return aborted;
      return {
        status: 'error', backoffMs: this.#nextBackoffMs(), commandId: cmd.command_id,
        error: 'Failed to report command result: ' + err.message,
      };
    }

    if (signal?.aborted) return aborted;
    this.#resetBackoff();
    return { status: 'ok', backoffMs: 0, commandId: cmd.command_id };
  }

  async runLoop(signal) {
    while (!signal?.aborted) {
      const outcome = await this.pollOnce(signal);
      if (signal?.aborted) break;
      if (outcome.status === 'error' && outcome.error) {
        this.#log(`poll error (${outcome.error}); retrying in ${outcome.backoffMs}ms`);
      }
      if (outcome.backoffMs > 0) {
        await sleep(outcome.backoffMs, signal);
      }
    }
  }
}

function isMainModule() {
  if (!process.argv[1]) return false;
  try {
    return import.meta.url === pathToFileURL(process.argv[1]).href;
  } catch {
    return false;
  }
}

if (isMainModule()) {
  const controller = new AbortController();
  const stop = () => controller.abort();
  process.on('SIGINT', stop);
  process.on('SIGTERM', stop);
  const worker = new FlockSidecarWorker();
  worker.runLoop(controller.signal).catch((err) => {
    process.stderr.write(`flock-sidecar: fatal error: ${err?.message || String(err)}\n`);
    process.exit(1);
  });
}
