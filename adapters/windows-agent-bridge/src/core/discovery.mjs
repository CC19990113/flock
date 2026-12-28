import {isolatedEnv, POWERSHELL, runChild} from './child.mjs';
import {local, scratch} from './workspace.mjs';
import {guard} from './errors.mjs';
import {isSemVer, MODULES} from '../config/schema.mjs';

export function discoveryPath(value = '') {
  // Retain the restricted ASCII set and allow printable Unicode in local directories.
  return value.split(';').filter(p => /^[A-Za-z]:\\(?:[A-Za-z0-9_. ()\\-]|[^\x00-\x7f\p{C}\p{Zl}\p{Zp}])+$/u.test(p)).join(';');
}

export function parseBinaryVersion(text) {
  // Strip only the CLI banner and one line terminator. Whitespace in a version is invalid.
  guard(typeof text === 'string', 'PROTOCOL_ERROR');
  const version = text.replace(/^(?:omp\/|flock |ngrok version |pi(?: v|\/| )?|v)/, '').replace(/\r?\n$/, '');
  guard(isSemVer(version), 'PROTOCOL_ERROR');
  return version;
}

export async function inspect(ids) {
  guard(Array.isArray(ids) && ids.every(id => MODULES.includes(id)), 'UNKNOWN_MODULE');
  if (!ids.length) return {};
  const box = scratch();
  try {
    const {USERPROFILE, LOCALAPPDATA, APPDATA} = process.env;
    const roots = [USERPROFILE, LOCALAPPDATA, APPDATA];
    guard(roots.every(dir => /^[a-z]:\\[^@\r\n]+$/i.test(dir)), 'UNSAFE_PATH');
    const env = isolatedEnv(box);
    // Only application lookup needs the user's search directories. Tool children
    // get the short, fixed system search path from isolatedEnv instead.
    const extra = discoveryPath(process.env.PATH);
    if (extra) env.PATH += ';' + extra;
    return await runChild({
      exe: POWERSHELL, box, env, timeoutMs: 25000,
      args: ['-NoLogo', '-NoProfile', '-NonInteractive', '-File', local('scripts/inspect.ps1'),
        '-Modules', ids.join(','), '-UserRoot', USERPROFILE, '-LocalRoot', LOCALAPPDATA, '-RoamingRoot', APPDATA],
      onExit(text) {
        const meta = JSON.parse(text);
        guard(ids.every(id => Array.isArray(meta[id]?.pids)), 'PROTOCOL_ERROR');
        return meta;
      },
    });
  } finally { box.cleanup(); }
}

export async function binaryVersion(id, exe) {
  guard(['pi','omp','flock','ngrok'].includes(id), 'UNKNOWN_MODULE');
  if (!exe) return null;
  const box = scratch();
  try {
    return await runChild({
      exe, args: [id === 'ngrok' ? 'version' : '--version'], box, agent: id,
      onExit: parseBinaryVersion,
    });
  } finally { box.cleanup(); }
}
