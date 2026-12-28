#!/usr/bin/env node
/**
 * Fail-open Antigravity lifecycle hook bridge for Flock.
 *
 * Reads Antigravity's camelCase JSON hook payload from stdin, forwards it to
 * `flock agy hook --event <EventName>` (inheriting environment variables such
 * as ANTIGRAVITY_LS_ADDRESS, ANTIGRAVITY_CSRF_TOKEN, ANTIGRAVITY_PROJECT_ID,
 * PLUGIN_ROOT, and PLUGIN_DATA), and emits the JSON hook response on stdout.
 *
 * Strict fail-open invariant: if `flock` is missing, `flockd` is offline,
 * or the invocation times out/fails, this script always writes `{}` to stdout
 * and exits with code 0 so Antigravity is never blocked or slowed down.
 */

import { spawnSync } from 'node:child_process';
import { accessSync, statSync, constants as fsConstants } from 'node:fs';
import { homedir } from 'node:os';
import { delimiter, join } from 'node:path';

const IS_WIN = process.platform === 'win32';
const BIN_NAME = IS_WIN ? 'flock.exe' : 'flock';
const HOOK_TIMEOUT_MS = 4000;

function isExecutableFile(filePath) {
  if (!filePath) return false;
  try {
    if (!statSync(filePath).isFile()) return false;
    accessSync(filePath, IS_WIN ? fsConstants.F_OK : fsConstants.X_OK);
    return true;
  } catch {
    return false;
  }
}

function resolveFlockBinary() {
  const override = process.env.FLOCK_BIN;
  if (override && isExecutableFile(override)) {
    return override;
  }

  const pathDirs = (process.env.PATH || '').split(delimiter).filter(Boolean);
  for (const dir of pathDirs) {
    const candidate = join(dir, BIN_NAME);
    if (isExecutableFile(candidate)) {
      return candidate;
    }
  }

  const home = homedir();
  const candidates = [];
  if (IS_WIN) {
    const localAppData = process.env.LOCALAPPDATA;
    const programFiles = process.env.ProgramFiles;
    if (localAppData) {
      candidates.push(
        join(localAppData, 'Flock', 'resources', BIN_NAME),
        join(localAppData, 'Flock', BIN_NAME),
      );
    }
    if (programFiles) {
      candidates.push(
        join(programFiles, 'Flock', 'resources', BIN_NAME),
        join(programFiles, 'Flock', BIN_NAME),
      );
    }
    candidates.push(
      join(home, '.local', 'bin', BIN_NAME),
      join(home, '.cargo', 'bin', BIN_NAME),
    );
  } else {
    candidates.push(
      join(home, '.local', 'bin', BIN_NAME),
      join(home, '.cargo', 'bin', BIN_NAME),
      '/opt/homebrew/bin/flock',
      '/usr/local/bin/flock',
      '/Applications/Flock.app/Contents/MacOS/flock',
      '/Applications/Flock.app/Contents/Resources/flock',
      join(home, 'Applications', 'Flock.app', 'Contents', 'MacOS', 'flock'),
      join(home, 'Applications', 'Flock.app', 'Contents', 'Resources', 'flock'),
    );
  }

  for (const candidate of candidates) {
    if (isExecutableFile(candidate)) {
      return candidate;
    }
  }

  return null;
}

const deadline = Date.now() + HOOK_TIMEOUT_MS;
let finished = false;
const inputTimer = setTimeout(failOpen, HOOK_TIMEOUT_MS);

function finish(value) {
  if (finished) return;
  finished = true;
  clearTimeout(inputTimer);
  process.stdin.destroy();
  process.exitCode = 0;
  process.stdout.write(JSON.stringify(value) + '\n');
}

function failOpen() {
  finish({});
}

let rawInput = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => {
  rawInput += chunk;
});
process.stdin.on('error', failOpen);
process.stdin.on('end', () => {
  if (finished) return;
  try {
    let eventName = process.argv[2] || '';
    if (!eventName && rawInput.trim()) {
      const parsedInput = JSON.parse(rawInput);
      if (typeof parsedInput?.hookEventName === 'string') {
        eventName = parsedInput.hookEventName;
      }
    }

    const flockBin = resolveFlockBinary();
    const remaining = deadline - Date.now();
    if (!flockBin || !eventName || remaining <= 0) {
      return failOpen();
    }

    const result = spawnSync(flockBin, ['agy', 'hook', '--event', eventName], {
      input: rawInput.trim() ? rawInput : '{}',
      encoding: 'utf8',
      timeout: remaining,
      killSignal: 'SIGKILL',
      windowsHide: true,
      env: process.env,
    });

    if (result.error || result.status !== 0) {
      return failOpen();
    }

    const out = (result.stdout || '').trim();
    if (!out) {
      return failOpen();
    }

    const parsedOut = JSON.parse(out);
    if (!parsedOut || typeof parsedOut !== 'object' || Array.isArray(parsedOut)) {
      return failOpen();
    }

    finish(parsedOut);
  } catch {
    failOpen();
  }
});
