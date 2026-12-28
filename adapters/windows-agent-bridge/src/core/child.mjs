import {spawn} from 'node:child_process';
import path from 'node:path';
import {StringDecoder} from 'node:string_decoder';
import {BridgeError, guard, safeError} from './errors.mjs';

const windows = process.env.SystemRoot || process.env.WINDIR || '';
export const POWERSHELL = path.join(windows, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');

// Construct from scratch. Never clone the caller's environment, shell profile,
// provider settings, npm config, proxy variables or live session identifiers.
export function isolatedEnv(box, agent = 'omp') {
  const {home, temp} = box;
  const sub = name => path.join(home, name);
  const agentDir = sub(agent === 'pi' ? '.pi\\agent' : '.omp\\agent');
  return {
    SystemRoot: windows, WINDIR: windows, ComSpec: windows + '\\System32\\cmd.exe',
    PATH: [windows + '\\System32', windows, path.dirname(POWERSHELL), path.dirname(process.execPath)].join(';'),
    ProgramFiles: process.env.ProgramFiles || path.join(path.parse(windows).root, 'Program Files'), ProgramData: sub('programdata'),
    HOME: home, USERPROFILE: home, HOMEDRIVE: path.parse(home).root.slice(0, 2), HOMEPATH: home.slice(2),
    APPDATA: sub('roaming'), LOCALAPPDATA: sub('local'), TEMP: temp, TMP: temp,
    XDG_CONFIG_HOME: sub('config'), XDG_DATA_HOME: sub('data'), XDG_CACHE_HOME: sub('cache'),
    XDG_STATE_HOME: sub('state'), PSModuleAnalysisCachePath: sub('ps-cache'),
    FLOCK_HOME: sub('flock'), OMP_CODING_AGENT_DIR: agentDir, PI_CODING_AGENT_DIR: agentDir,
    PI_SKIP_VERSION_CHECK: '1', NO_UPDATE_NOTIFIER: '1', DO_NOT_TRACK: '1', NO_COLOR: '1', CI: '1',
    LANG: 'en_US.UTF-8',
  };
}

export function classifyExit(stderr) {
  if (/no (?:default |available |configured )?models?\b|model not found/i.test(stderr)) return 'NO_MODEL';
  if (/not logged in|\/login\b|no api key|unauthori[sz]ed|authentication required/i.test(stderr)) return 'LOGIN_REQUIRED';
  return 'PROCESS_FAILED';
}

// No shell. On error the caller receives only a code. Only a supplied parser sees
// stdout. Interactive protocol parsers may finish the owned process early.
export async function runChild({exe, args, box, agent, timeoutMs = 20000, maxBytes = 262144,
  input = '', onLine, onExit, signal, env = isolatedEnv(box, agent)}) {
  guard(path.isAbsolute(exe) && /\.exe$/i.test(exe) && Array.isArray(args), 'INVALID_ARGUMENT');
  guard(!signal?.aborted, 'CANCELLED');
  return new Promise((resolve, reject) => {
    let child;
    try {
      child = spawn(exe, args, {cwd: box.dir, env, windowsHide: true, shell: false, stdio: 'pipe'});
    } catch { return reject(new BridgeError('PROCESS_FAILED')); }
    const decoder = new StringDecoder('utf8');
    let bytes = 0, pending = '', stderr = '', settled = false, finished = false, result, fault;
    let closeTimer;
    const finish = (value, error) => {
      if (finished) return;
      finished = true;
      result = value;
      fault = error;
      if (settled) return; // A final unterminated line can be parsed in settle().
      clearTimeout(timer);
      // 'close' can lag 'exit' indefinitely if a descendant inherited stdio.
      closeTimer = setTimeout(() => {
        if (settled) return;
        if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
        child.stdin.destroy();
        child.stdout.destroy();
        child.stderr.destroy();
        settle(child.exitCode);
      }, 500);
      child.stdin.end();
      if (child.exitCode === null && child.signalCode === null) child.kill();
    };
    const stop = code => finish(undefined, new BridgeError(code));
    const abort = () => stop('CANCELLED');
    const timer = setTimeout(() => stop('PROCESS_TIMEOUT'), timeoutMs);
    signal?.addEventListener('abort', abort, {once: true});
    const control = {
      write(message) {
        if (!finished && child.stdin.writable) child.stdin.write(JSON.stringify(message) + '\n');
      },
      finish(value) { finish(value); },
      fail: stop,
    };
    const consume = line => {
      if (finished || !line.trim()) return;
      try { onLine(line, control); } catch (err) { finish(undefined, safeError(err)); }
    };
    child.on('error', () => stop('PROCESS_FAILED'));
    child.stdin.on('error', () => {}); // An early CLI exit is classified below.
    child.stdout.on('data', chunk => {
      if (finished) return;
      if ((bytes += chunk.length) > maxBytes) return stop('OUTPUT_LIMIT');
      pending += decoder.write(chunk);
      if (onLine) {
        const lines = pending.split(/\r?\n/);
        pending = lines.pop();
        for (const line of lines) consume(line);
      }
    });
    child.stderr.on('data', chunk => {
      if (finished) return;
      if ((bytes += chunk.length) > maxBytes) return stop('OUTPUT_LIMIT');
      if (stderr.length < 8192) stderr += chunk.toString('utf8').slice(0, 8192 - stderr.length);
    });
    function settle(code) {
      if (settled) return;
      settled = true;
      clearTimeout(closeTimer);
      clearTimeout(timer);
      signal?.removeEventListener('abort', abort);
      pending += decoder.end();
      if (onLine) consume(pending);
      if (fault) return reject(fault);
      if (finished) return resolve(result);
      if (code !== 0) {
        const error = new BridgeError(classifyExit(stderr));
        if (Number.isInteger(code)) error.exitCode = code;
        if (stderr.includes('No default model')) error.diagnostic = 'No default model';
        return reject(error);
      }
      try { resolve(onExit ? onExit(onLine ? '' : pending) : undefined); }
      catch (err) { reject(safeError(err)); }
    }
    child.once('close', settle);
    if (onLine && typeof input === 'object') control.write(input);
    else child.stdin.end(input, 'utf8');
  });
}
