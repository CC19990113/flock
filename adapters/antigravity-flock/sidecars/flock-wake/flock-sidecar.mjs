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
const MAX_SEEN_COMMAND_IDS = 256;
const SEEN_COMMAND_TTL_MS = 10 * 60_000;
const RESULT_RETRY_BACKOFFS_MS = [250, 500];
const NO_AGENTAPI_RETRY_MS = 60_000;
const BACKOFF_SCHEDULE_MS = [1_000, 2_000, 4_000, 8_000, 15_000];
const IS_WIN = process.platform === 'win32';
const SESSION_ID_RE = /^[A-Za-z0-9._:-]{1,128}$/;
const COMMAND_ID_RE = /^[A-Za-z0-9._:-]{1,128}$/;
const STRICT_LOOPBACK_HOSTS = new Set(['127.0.0.1', 'localhost', 'localhost.', '[::1]']);

export function isValidSessionId(value) {
  return (
    typeof value === 'string' &&
    SESSION_ID_RE.test(value) &&
    value !== '.' &&
    value !== '..' &&
    !value.includes('..')
  );
}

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

function extractRawAuthorityHost(candidate) {
  const schemeEnd = candidate.indexOf('://');
  if (schemeEnd < 0) return null;
  const authorityStart = schemeEnd + 3;
  let authorityEnd = candidate.length;
  for (const delimiterChar of ['/', '?', '#']) {
    const idx = candidate.indexOf(delimiterChar, authorityStart);
    if (idx >= 0 && idx < authorityEnd) authorityEnd = idx;
  }
  const authority = candidate.slice(authorityStart, authorityEnd);
  if (!authority || authority.includes('@')) return null;
  if (authority.startsWith('[')) {
    const close = authority.indexOf(']');
    if (close < 0) return null;
    return authority.slice(0, close + 1).toLowerCase();
  }
  const colon = authority.lastIndexOf(':');
  return (colon >= 0 ? authority.slice(0, colon) : authority).toLowerCase();
}

function extractRawOriginSuffix(candidate) {
  const schemeEnd = candidate.indexOf('://');
  if (schemeEnd < 0) return candidate;
  const authorityStart = schemeEnd + 3;
  let suffixStart = candidate.length;
  for (const delimiterChar of ['/', '?', '#']) {
    const idx = candidate.indexOf(delimiterChar, authorityStart);
    if (idx >= 0 && idx < suffixStart) suffixStart = idx;
  }
  return suffixStart < candidate.length ? candidate.slice(suffixStart) : '';
}

export function normalizeFlockBaseUrl(rawValue) {
  const raw = String(rawValue ?? '').trim();
  if (!raw) throw new Error('FLOCK_ADDR must not be empty');

  const explicitScheme = /^([A-Za-z][A-Za-z0-9+.-]*):\/\//.exec(raw);
  if (explicitScheme && !/^https?$/i.test(explicitScheme[1])) {
    throw new Error('FLOCK_ADDR protocol must be http: or https:, got ' + explicitScheme[1] + ':');
  }
  const candidate = /^https?:\/\//i.test(raw) ? raw : 'http://' + raw;

  let parsed;
  try {
    parsed = new URL(candidate);
  } catch (err) {
    throw new Error('FLOCK_ADDR is not a valid http(s) origin: ' + (err?.message || String(err)));
  }

  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    throw new Error('FLOCK_ADDR protocol must be http: or https:');
  }
  if (parsed.username || parsed.password || candidate.includes('@')) {
    throw new Error('FLOCK_ADDR must not contain userinfo');
  }
  if (parsed.search || parsed.hash) {
    throw new Error('FLOCK_ADDR must not contain a query string or fragment');
  }
  if (parsed.pathname !== '' && parsed.pathname !== '/') {
    throw new Error('FLOCK_ADDR must be an origin without a path');
  }
  const rawSuffix = extractRawOriginSuffix(candidate);
  if (rawSuffix && rawSuffix !== '/') {
    throw new Error('FLOCK_ADDR must be an origin without a non-root path, query, or fragment');
  }

  const rawHost = extractRawAuthorityHost(candidate);
  const parsedHost = parsed.hostname.toLowerCase();
  if (
    !rawHost ||
    !STRICT_LOOPBACK_HOSTS.has(rawHost) ||
    !STRICT_LOOPBACK_HOSTS.has(parsedHost)
  ) {
    throw new Error(
      'FLOCK_ADDR host must be an explicit loopback origin (127.0.0.1, [::1], localhost, or localhost.)',
    );
  }
  return parsed.origin;
}

export function resolveFlockBaseUrl(env = process.env) {
  const rawAddr =
    typeof env.FLOCK_ADDR === 'string' && env.FLOCK_ADDR.trim()
      ? env.FLOCK_ADDR.trim()
      : DEFAULT_ADDR;
  return normalizeFlockBaseUrl(rawAddr);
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
  if (!isValidSessionId(conversationId)) {
    return Promise.resolve({
      ok: false,
      outcomeUncertain: false,
      error:
        'invalid conversation_id: expected 1..=128 ASCII characters from [A-Za-z0-9._:-]',
      stdout: '',
      stderr: '',
    });
  }

  return new Promise((resolve) => {
    const executable = typeof binPath === 'string' ? binPath : '';
    const ext = extname(executable).toLowerCase();
    const promptText = String(prompt ?? '');
    let command = executable;
    let args = ['send-message', conversationId, promptText];
    let windowsVerbatimArguments = false;

    if (ext === '.mjs' || ext === '.js') {
      command = process.execPath;
      args = [executable, 'send-message', conversationId, promptText];
    } else if (IS_WIN && (ext === '.cmd' || ext === '.bat')) {
      if (!executable || /["%\0\r\n]/.test(executable)) {
        resolve({
          ok: false,
          outcomeUncertain: false,
          error: 'unsafe Windows .cmd/.bat agentapi path rejected',
          stdout: '',
          stderr: '',
        });
        return;
      }
      const quoted = [
        '"' + executable + '"',
        '"send-message"',
        '"' + conversationId + '"',
        '"' + sanitizeCmdBatchArg(promptText) + '"',
      ].join(' ');
      command = process.env.ComSpec || 'cmd.exe';
      // /s strips the outer quote pair; /v:off disables delayed !expansion!.
      args = ['/d', '/v:off', '/s', '/c', '"' + quoted + '"'];
      windowsVerbatimArguments = true;
    }

    execFile(
      command,
      args,
      {
        shell: false,
        windowsVerbatimArguments,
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
            outcomeUncertain: Boolean(error.killed || error.signal),
            error: truncate(msg),
            stdout: out,
            stderr: errOut,
          });
          return;
        }
        resolve({
          ok: true,
          outcomeUncertain: false,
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
  #resultTimeoutMs;
  #resultRetryBackoffsMs;
  #fetchImpl;
  #log;
  #backoffIdx = 0;
  #seenCommands = new Map();

  constructor(options = {}) {
    this.#env = options.env || process.env;
    this.#baseUrl = normalizeFlockBaseUrl(options.baseUrl || resolveFlockBaseUrl(this.#env));
    this.#pollTimeoutSecs = options.pollTimeoutSecs ?? DEFAULT_POLL_TIMEOUT_SECS;
    this.#agentApiTimeoutMs = options.agentApiTimeoutMs ?? AGENTAPI_TIMEOUT_MS;
    this.#resultTimeoutMs = options.resultTimeoutMs ?? RESULT_TIMEOUT_MS;
    this.#resultRetryBackoffsMs = Array.isArray(options.resultRetryBackoffsMs)
      ? options.resultRetryBackoffsMs
      : RESULT_RETRY_BACKOFFS_MS;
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

  #pruneSeenCommands(now = Date.now()) {
    for (const [commandId, entry] of this.#seenCommands) {
      if (now - entry.seenAt > SEEN_COMMAND_TTL_MS) {
        this.#seenCommands.delete(commandId);
      }
    }
    while (this.#seenCommands.size > MAX_SEEN_COMMAND_IDS) {
      const oldest = this.#seenCommands.keys().next().value;
      if (oldest === undefined) break;
      this.#seenCommands.delete(oldest);
    }
  }

  #getSeenCommand(commandId) {
    this.#pruneSeenCommands();
    return this.#seenCommands.get(commandId);
  }

  #rememberSeenCommand(commandId, state, outcome) {
    this.#pruneSeenCommands();
    this.#seenCommands.delete(commandId);
    this.#seenCommands.set(commandId, {
      state,
      outcome: outcome ? { ...outcome } : undefined,
      seenAt: Date.now(),
    });
    this.#pruneSeenCommands();
  }

  #resultPayload(commandId, outcome) {
    return {
      command_id: commandId,
      ok: Boolean(outcome.ok),
      outcome_uncertain: Boolean(outcome.outcomeUncertain),
      error: outcome.error ?? null,
      stdout: outcome.stdout ?? '',
      stderr: outcome.stderr ?? '',
    };
  }

  async #postResult(payload) {
    const url = this.#baseUrl + '/api/v1/adapters/antigravity/sidecar/result';
    const maxAttempts = this.#resultRetryBackoffsMs.length + 1;
    let lastError = 'unknown result-report failure';

    for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
      let retryable = true;
      try {
        const res = await this.#fetchImpl(url, {
          method: 'POST',
          headers: this.#buildHeaders({ 'Content-Type': 'application/json' }),
          body: JSON.stringify(payload),
          redirect: 'error',
          signal: AbortSignal.timeout(this.#resultTimeoutMs),
        });
        if (res.ok) {
          await res.body?.cancel().catch(() => {});
          return true;
        }
        lastError = 'HTTP ' + res.status;
        retryable = res.status === 408 || res.status === 429 || res.status >= 500;
        await res.body?.cancel().catch(() => {});
      } catch (err) {
        lastError = err?.message || String(err);
      }

      if (!retryable || attempt + 1 >= maxAttempts) break;
      await sleep(this.#resultRetryBackoffsMs[attempt]);
    }

    this.#log('failed to report sidecar result for ' + payload.command_id + ': ' + lastError);
    return false;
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
        redirect: 'error',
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

    if (typeof cmd.command_id !== 'string' || !COMMAND_ID_RE.test(cmd.command_id)) {
      return {
        status: 'error',
        backoffMs: this.#nextBackoffMs(),
        error: 'invalid sidecar command_id',
      };
    }
    const commandId = cmd.command_id;

    const seen = this.#getSeenCommand(commandId);
    if (seen?.state === 'done') {
      // Redelivery after a lost result POST: replay the cached result, never agentapi.
      await this.#postResult(this.#resultPayload(commandId, seen.outcome));
      return { status: 'ok', backoffMs: 0, commandId, duplicate: true };
    }
    if (seen?.state === 'started') {
      // Another poll already claimed this command and is responsible for reporting it.
      return { status: 'ok', backoffMs: 0, commandId, duplicate: true };
    }

    let outcome;
    if (cmd.kind !== 'send_message' || !isValidSessionId(cmd.conversation_id)) {
      const errorText =
        cmd.kind !== 'send_message'
          ? 'unsupported sidecar command kind: ' +
            truncate(String(cmd.kind || 'unknown'), 64)
          : 'invalid conversation_id: rejected by allowlist';
      outcome = {
        ok: false,
        outcomeUncertain: false,
        error: errorText,
        stdout: '',
        stderr: '',
      };
      this.#rememberSeenCommand(commandId, 'done', outcome);
    } else {
      this.#rememberSeenCommand(commandId, 'started');
      try {
        outcome = await runAgentApiSendMessage(
          agentApiBin,
          cmd.conversation_id,
          String(cmd.prompt ?? ''),
          this.#agentApiTimeoutMs,
        );
      } catch (err) {
        outcome = {
          ok: false,
          outcomeUncertain: true,
          error: err?.message || String(err),
          stdout: '',
          stderr: '',
        };
      }
      this.#rememberSeenCommand(commandId, 'done', outcome);
    }

    await this.#postResult(this.#resultPayload(commandId, outcome));
    return { status: 'ok', backoffMs: 0, commandId };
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
