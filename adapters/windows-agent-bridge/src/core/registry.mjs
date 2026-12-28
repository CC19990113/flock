import {AGENTS, MODULES, validateConfig} from '../config/schema.mjs';
import {guard, safeError} from './errors.mjs';
import {ADAPTER_METHODS} from './adapter.mjs';

export class Registry {
  #modules = new Map();
  #config;
  constructor(config) { this.#config = structuredClone(validateConfig(config)); }
  register(id, factory) {
    guard(MODULES.includes(id), 'UNKNOWN_MODULE');
    guard(!this.#modules.has(id) && typeof factory === 'function', 'CONFIG_INVALID');
    const settings = this.#config.modules[id];
    if (!settings.enabled) return this;
    const mod = factory(Object.freeze({...settings}));
    const methods = AGENTS.includes(id) ? ADAPTER_METHODS : ['discover','healthCheck','getStatus'];
    guard(mod?.id === id && methods.every(method => typeof mod[method] === 'function'), 'INTERFACE_UNVERIFIED');
    this.#modules.set(id, mod);
    return this;
  }
  get(id) {
    guard(MODULES.includes(id), 'UNKNOWN_MODULE');
    guard(this.#config.modules[id].enabled, 'DISABLED');
    guard(this.#modules.has(id), 'UNAVAILABLE');
    return this.#modules.get(id);
  }
  async check(ids = MODULES) {
    return Promise.all(ids.map(async id => {
      try { return await this.get(id).healthCheck(); }
      catch (e) {
        const {code} = safeError(e);
        return {id: MODULES.includes(id) ? id : 'unknown', status: code === 'DISABLED' ? 'disabled' : 'blocked', reason: code};
      }
    }));
  }
  async stop() {
    const stopped = await Promise.allSettled([...this.#modules.values()].map(mod => mod.stop?.()));
    if (stopped.some(s => s.status === 'rejected')) throw safeError(stopped.find(s => s.status === 'rejected').reason);
  }
}
