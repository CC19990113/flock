import {guard} from '../core/errors.mjs';

export const LOOPBACK = 'http://127.0.0.1:47200';
export const SECURITY = Object.freeze({
  loopback_only: true, skip_permissions: false, workspace_projection: false,
  remote_verify: false, bulk_adopt_mcp_skills: false,
});
export const MODULES = Object.freeze(['flock', 'omp', 'pi', 'hermes', 'ngrok']);
export const AGENTS = Object.freeze(['omp', 'pi', 'hermes']);

// Bound the entire observation, including prerelease and build identifiers.
const semver = /^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/;
export function isSemVer(value) {
  if (typeof value !== 'string' || value.length > 64) return false;
  const match = semver.exec(value);
  return !!match && !match[1]?.split('.').some(id => /^0\d+$/.test(id));
}

const origin = /^https:\/\/(?!xn--)[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.ngrok(?:-free)?\.(?:app|dev)$/;
export function publicOrigin(value) {
  guard(typeof value === 'string' && value.length < 100 && origin.test(value)
    && new URL(value).origin === value, 'URL_INVALID');
  return value;
}

export function exactKeys(value, keys) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    && Object.getPrototypeOf(value) === Object.prototype
    && Object.keys(value).length === keys.length && keys.every(k => Object.hasOwn(value, k));
}

export function validateConfig(config) {
  const check = (test) => guard(test, 'CONFIG_INVALID');
  check(exactKeys(config, ['schemaVersion', 'security', 'modules']) && config.schemaVersion === 1);
  check(exactKeys(config.security, Object.keys(SECURITY)));
  for (const [key, required] of Object.entries(SECURITY)) check(config.security[key] === required);
  const modules = config.modules;
  check(exactKeys(modules, MODULES));
  const fields = {flock: ['url'], omp: ['mode', 'timeoutMs'], pi: ['timeoutMs'], hermes: [], ngrok: ['url']};
  for (const id of MODULES) {
    check(exactKeys(modules[id], ['enabled', ...fields[id]]) && typeof modules[id].enabled === 'boolean');
  }
  check(modules.flock.url === LOOPBACK);
  check(['json', 'rpc'].includes(modules.omp.mode));
  for (const agent of [modules.omp, modules.pi]) {
    check(Number.isSafeInteger(agent.timeoutMs) && agent.timeoutMs >= 3000 && agent.timeoutMs <= 120000);
  }
  if (modules.ngrok.url !== null) publicOrigin(modules.ngrok.url);
  return config;
}
