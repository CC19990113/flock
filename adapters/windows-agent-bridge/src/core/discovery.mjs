import {isolatedEnv, POWERSHELL, runChild} from './child.mjs';
import {local, scratch} from './workspace.mjs';
import {guard} from './errors.mjs';
import {MODULES} from '../config/schema.mjs';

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
    env.PATH += ';' + (process.env.PATH ?? '').split(';').filter(p =>
      /^[a-z]:\\[\w .()\\-]+$/i.test(p)).join(';');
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
      onExit(text) {
        const match = /^(?:omp\/|flock |ngrok version |pi(?: v|\/| )?|v)?(\d{1,4}\.\d{1,4}\.\d{1,5}(?:-msix-stable|-stable)?)$/.exec(text.trim());
        guard(match, 'PROTOCOL_ERROR');
        return match[1];
      },
    });
  } finally { box.cleanup(); }
}
