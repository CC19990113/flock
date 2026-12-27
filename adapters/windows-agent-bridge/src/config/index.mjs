import fs from 'node:fs';
import {guard, fail} from '../core/errors.mjs';
import {atomicWrite, local, pretty, readSmall, withEditLock} from '../core/workspace.mjs';
import {MODULES, validateConfig} from './schema.mjs';

const TEMPLATE = 'config/flock-bridge.template.json';
const LOCAL = 'config/flock-bridge.local.json';

export function parseConfig(json) {
  try {
    // Schema has only plain ASCII field names. Count keys before JSON.parse
    // collapses duplicates, and reject escaped field names.
    const keys = json.match(/"(?:[^"\\]|\\.)*"\s*:/g) ?? [];
    const value = JSON.parse(json);
    const count = obj => obj && typeof obj === 'object'
      ? Object.values(obj).reduce((n, v) => n + count(v), Object.keys(obj).length) : 0;
    guard(keys.length === count(value) && keys.every(k => !k.includes('\\')), 'CONFIG_INVALID');
    return validateConfig(value);
  } catch { fail('CONFIG_INVALID'); }
}

export function loadConfig(file = LOCAL) {
  return parseConfig(readSmall(fs.existsSync(local(file)) ? file : TEMPLATE));
}

export function toggle(id, enabled, file = LOCAL) {
  guard(MODULES.includes(id), 'UNKNOWN_MODULE');
  guard(typeof enabled === 'boolean' && (file === LOCAL || /^state\/scratch\/run-[a-zA-Z0-9]{6}\/config\.json$/.test(file)), 'INVALID_ARGUMENT');
  return withEditLock(file, () => {
    const config = loadConfig(file);
    config.modules[id].enabled = enabled;
    atomicWrite(file, pretty(validateConfig(config)));
    return {module: id, enabled, scope: 'bridge_only'};
  });
}
