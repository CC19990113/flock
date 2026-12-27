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
import { homedir } from 'node:os';
import { delimiter, extname, join } from 'node:path';
import { pathToFileURL } from 'node:url';

const DEFAULT_ADDR = '127.0.0.1:47200';
const DEFAULT_POLL_TIMEOUT_SECS = 60;
const FETCH_TIMEOUT_SLACK_MS = 10_000;
const RESULT_TIMEOUT_MS = 10_000;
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
  const rawAddr = env.FLOCK_ADDR?.trim() || DEFAULT_ADDR;
  const base = /^https?:\/\//i.test(rawAddr) ? rawAddr : `http://${rawAddr}`;
  return base.replace(/\/+$/, '');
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
) {
  return new Promise((resolve) => {
    const ext = extname(binPath).toLowerCase();
    let command = binPath;
    let args = ['send-message', conversationId, prompt];
    let useShell = false;

    if (ext === '.mjs' || ext === '.js') {
      command = process.execPath;
      args = [binPath, 'send-message', conversationId, prompt];
    } else if (IS_WIN && (ext === '.cmd' || ext === '.bat')) {
      command = process.env.ComSpec || 'cmd.exe';
      args = ['/d', '/c', binPath, 'send-message', conversationId, sanitizeCmdBatchArg(prompt)];
      useShell = false;
    }

    execFile(
      command,
      args,
      {
        shell: useShell,
        windowsHide: true,
        timeout: timeoutMs,
        maxBuffer: 4 * 1024 * 1024,
      },
      (error, stdout, stderr) => {
        const out = truncate(stdout || '');
        const errOut = truncate(stderr || '');
        if (error) {
          const msg = errOut.trim() || error.message || 'agentapi send-message failed';
          resolve({
            ok: false,
            error: truncate(msg),
            stdout: out,
            stderr: errOut,
          });
          return;
        }
        resolve({
          ok: true,
          error: null,
          stdout: out,
          stderr: errOut,
        });
      },
    );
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

  constructor(options = {}) {
    this.#env = options.env || process.env;
    this.#baseUrl = options.baseUrl || resolveFlockBaseUrl(this.#env);
    this.#pollTimeoutSecs = options.pollTimeoutSecs ?? DEFAULT_POLL_TIMEOUT_SECS;
    this.#agentApiTimeoutMs = options.agentApiTimeoutMs ?? AGENTAPI_TIMEOUT_MS;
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

  async #postResult(payload) {
    const url = `${this.#baseUrl}/api/v1/adapters/antigravity/sidecar/result`;
    const res = await this.#fetchImpl(url, {
      method: 'POST',
      headers: this.#buildHeaders({ 'Content-Type': 'application/json' }),
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(RESULT_TIMEOUT_MS),
    });
    if (!res.ok) {
      this.#log(`failed to report sidecar result for ${payload.command_id}: HTTP ${res.status}`);
    }
  }

  /**
   * Executes one long-poll cycle. Returns `{ status: 'ok' | 'no_agentapi' | 'error', backoffMs, commandId? }`.
   */
  async pollOnce(signal) {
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
      if (res.status === 401 || res.status >= 500) {
        return {
          status: 'error',
          backoffMs: this.#nextBackoffMs(),
          error: `HTTP ${res.status}`,
        };
      }
      return {
        status: 'error',
        backoffMs: this.#nextBackoffMs(),
        error: `HTTP ${res.status}`,
      };
    }

    this.#resetBackoff();
    let data;
    try {
      data = await res.json();
    } catch (err) {
      return {
        status: 'error',
        backoffMs: this.#nextBackoffMs(),
        error: `invalid JSON: ${err?.message || String(err)}`,
      };
    }

    const cmd = data?.command;
    if (!cmd || typeof cmd !== 'object' || !cmd.command_id) {
      return { status: 'ok', backoffMs: data?.timed_out ? 500 : 0 };
    }

    if (cmd.kind !== 'send_message' || !cmd.conversation_id) {
      await this.#postResult({
        command_id: cmd.command_id,
        ok: false,
        error: `unsupported sidecar command kind: ${cmd.kind || 'unknown'}`,
        stdout: '',
        stderr: '',
      }).catch(() => {});
      return { status: 'ok', backoffMs: 0, commandId: cmd.command_id };
    }

    const outcome = await runAgentApiSendMessage(
      agentApiBin,
      String(cmd.conversation_id),
      String(cmd.prompt ?? ''),
      this.#agentApiTimeoutMs,
    );
    await this.#postResult({
      command_id: cmd.command_id,
      ok: outcome.ok,
      error: outcome.error,
      stdout: outcome.stdout,
      stderr: outcome.stderr,
    }).catch((err) => {
      this.#log(`error posting result for ${cmd.command_id}: ${err?.message || String(err)}`);
    });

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
