import {AgentAdapter} from '../../core/adapter.mjs';
import {fail} from '../../core/errors.mjs';

// Detection only, including when a future installation marker appears.
export class HermesAdapter extends AgentAdapter {
  constructor(settings, meta) { super('hermes', settings, meta); }
  async probe() {
    const {command, pids, service, markers, locationsChecked} = this.meta;
    const found = command || service || pids.length > 0 || markers.length > 0;
    return {
      status: found ? 'blocked' : 'not_installed',
      reason: found ? 'INTERFACE_UNVERIFIED' : 'NOT_INSTALLED',
      command, pids, service, markers, locationsChecked, transport: null,
    };
  }
  async execute() { fail('INTERFACE_UNVERIFIED'); }
}
