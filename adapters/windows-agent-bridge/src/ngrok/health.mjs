import {binaryVersion} from '../core/discovery.mjs';
import {agentApi, publicHealth} from '../core/http.mjs';
import {guard, safeError} from '../core/errors.mjs';
import {publicOrigin} from '../config/schema.mjs';

export async function verifyHttps(origin, flock, readPublic = publicHealth) {
  const url = publicOrigin(origin);
  const local = await flock.healthCheck();
  guard(local.status === 'healthy' && local.loopbackOnly && local.health?.ok, 'HEALTH_UNVERIFIED');
  const response = await readPublic(url);
  const {health, status} = response;
  const match = status === 200 && health?.ok === true && health.version === local.health.version
    && health.pid === local.health.pid && health.paused === local.health.paused;
  return {status: match ? 'verified' : 'blocked', http: status,
    ...(match ? {matchesLocal: true} : {reason: status === 403 ? 'HOST_NOT_ALLOWED' : 'HEALTH_UNVERIFIED'})};
}

export class NgrokModule {
  id = 'ngrok';
  #status = {id: 'ngrok', status: 'unknown'};
  constructor(settings, meta, readApi = agentApi, version = binaryVersion) {
    this.enabled = settings.enabled;
    this.meta = meta;
    this.readApi = readApi;
    this.version = version;
  }
  async discover() { return this.healthCheck(); }
  getStatus() { return structuredClone(this.#status); }
  async healthCheck() {
    guard(this.enabled, 'DISABLED');
    const {exe, service, pids, listeners} = this.meta;
    const base = {id: this.id, service, pids, listeners, cli: Boolean(exe),
      msix: /\\WindowsApps\\/i.test(exe ?? '')};
    try {
      base.version = await this.version('ngrok', exe);
      base.msix ||= base.version?.includes('msix') ?? false;
      const owner = listeners.length === 1 && listeners[0].address === '127.0.0.1'
        && pids.includes(listeners[0].pid);
      if (listeners.length && !owner) {
        this.#status = {...base, status: 'blocked', reason: 'PORT_CONFLICT'};
      } else {
        const api = await this.readApi();
        const available = owner && api.status === 200 && api.json;
        const status = available ? 'healthy' : (!exe && !service && !pids.length ? 'not_installed' : 'degraded');
        this.#status = {...base, status, api,
          ...(!available ? {reason: api.reason ?? 'API_UNVERIFIED'} : {})};
      }
    } catch (err) { this.#status = {...base, status: 'blocked', reason: safeError(err).code}; }
    return this.getStatus();
  }
}
