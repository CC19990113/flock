import {CliAgent} from '../../core/cli-agent.mjs';

export class PiAdapter extends CliAgent {
  constructor(settings, meta) { super('pi', settings, meta); }
  async probe() {
    const {exe, ...evidence} = this.meta;
    if (!exe) {
      const partial = evidence.profile || evidence.shim || evidence.piManifest
        || evidence.ompPackageDir || evidence.pids.length > 0;
      return {...evidence, status: partial ? 'blocked' : 'not_installed',
        reason: partial ? 'INTERFACE_UNVERIFIED' : 'NOT_INSTALLED', standalone: false};
    }
    // Never alias OMP or a persistent terminal to Pi. A native pi.exe must
    // advertise JSON print mode and the isolation switches before we use it.
    return {...evidence, ...await this.inspectBinary(), standalone: true};
  }
}
