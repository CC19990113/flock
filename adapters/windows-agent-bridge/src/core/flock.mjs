import {binaryVersion} from './discovery.mjs';
import {guard, safeError} from './errors.mjs';
import {localHealth} from './http.mjs';
import {isSemVer, LOOPBACK, publicOrigin, SECURITY} from '../config/schema.mjs';

export function onlyFlockLoopback(meta) {
  return meta.listeners.length === 1 && meta.listeners[0].address === '127.0.0.1'
    && meta.pids.includes(meta.listeners[0].pid);
}

export class FlockBridge {
  id = 'flock';
  #status = {id: 'flock', status: 'unknown'};
  constructor(settings, meta, readHealth = localHealth, version = binaryVersion) {
    guard(settings.url === LOOPBACK, 'CONFIG_INVALID');
    this.enabled = settings.enabled;
    this.meta = meta;
    this.readHealth = readHealth;
    this.version = version;
  }
  getStatus() { return structuredClone(this.#status); }
  async discover() { return this.healthCheck(); }
  async healthCheck() {
    guard(this.enabled, 'DISABLED');
    const {exe, pids, listeners} = this.meta;
    const base = {id: this.id, url: LOOPBACK, pids, listeners, loopbackOnly: onlyFlockLoopback(this.meta)};
    try {
      const cliVersion = await this.version('flock', exe);
      guard(cliVersion === null || isSemVer(cliVersion), 'PROTOCOL_ERROR');
      base.cliVersion = cliVersion;
      guard(base.loopbackOnly, listeners.length ? 'UNSAFE_BIND' : 'UNAVAILABLE');
      const {status, health} = await this.readHealth();
      base.http = status;
      guard(status === 200 && health?.ok === true && health.pid === listeners[0].pid
        && isSemVer(health.version), 'HEALTH_UNVERIFIED');
      this.#status = {...base, status: health.paused ? 'paused' : 'healthy', version: health.version, health};
    } catch (e) {
      this.#status = {...base, status: 'blocked', reason: safeError(e).code};
    }
    return this.getStatus();
  }
}

// Review text only. This project has no code path to execute these commands.
export function federationPlan(origin) {
  const url = publicOrigin(origin);
  return {
    dryRun: true, security: SECURITY, target: LOOPBACK,
    externalUrl: url,
    reviewCommand: 'flock.exe --url ' + LOOPBACK + ' federation config --listen loopback --external-url ' + url
      + ' --allow-any-tunnel-host false --allow-remote-verify-cmd false --workspace-projection false'
      + ' --allow-unbound-node-identity false --discoverable false --allow-lan-pairing false',
    manual: 'Review the existing URL and host list privately. Preserve unrelated entries. Enable inbound federation only after the scoped review.',
  };
}
