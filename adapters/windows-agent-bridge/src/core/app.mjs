import {MODULES, validateConfig} from '../config/schema.mjs';
import {inspect} from './discovery.mjs';
import {Registry} from './registry.mjs';
import {FlockBridge} from './flock.mjs';
import {OmpAdapter} from '../adapters/omp/index.mjs';
import {PiAdapter} from '../adapters/pi/index.mjs';
import {HermesAdapter} from '../adapters/hermes/index.mjs';
import {NgrokModule} from '../ngrok/health.mjs';
import {guard} from './errors.mjs';

const classes = Object.freeze({flock: FlockBridge, omp: OmpAdapter, pi: PiAdapter, hermes: HermesAdapter, ngrok: NgrokModule});
export async function buildRegistry(config, ids = MODULES, discover = inspect) {
  validateConfig(config);
  guard(Array.isArray(ids) && ids.every(id => MODULES.includes(id)), 'UNKNOWN_MODULE');
  const active = ids.filter(id => config.modules[id].enabled);
  const meta = active.length ? await discover(active) : {};
  const registry = new Registry(config);
  for (const id of active) registry.register(id, settings => new classes[id](settings, meta[id]));
  return registry;
}
