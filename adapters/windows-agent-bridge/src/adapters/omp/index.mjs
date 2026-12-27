import {randomUUID} from 'node:crypto';
import {CliAgent, agentArgs} from '../../core/cli-agent.mjs';
import {runChild} from '../../core/child.mjs';
import {eventReader} from '../../core/protocol.mjs';
import {guard} from '../../core/errors.mjs';
import {scratch} from '../../core/workspace.mjs';

export class OmpAdapter extends CliAgent {
  constructor(settings, meta) { super('omp', settings, meta); }
  async probe() { return this.inspectBinary(); }
  async checkAcp() {
    this.ensureEnabled();
    const {compatible, canAcp} = this.getStatus();
    guard(compatible && canAcp, 'INTERFACE_UNVERIFIED');
    const box = scratch();
    const timeoutMs = Math.min(15000, this.settings.timeoutMs);
    try {
      return await runChild({exe: this.meta.exe, box, timeoutMs,
        args: agentArgs('omp', 'acp', box, timeoutMs, 'ephemeral'),
        input: {jsonrpc: '2.0', id: 1, method: 'initialize', params: {
          protocolVersion: 1, clientCapabilities: {}, clientInfo: {name: 'flock-bridge', version: '1.0.0'},
        }},
        onLine(line, control) {
          let event;
          try { event = JSON.parse(line); } catch { return control.fail('PROTOCOL_ERROR'); }
          if (event.id !== 1) return;
          guard(event.jsonrpc === '2.0' && event.result?.protocolVersion === 1
            && event.result.agentCapabilities && typeof event.result.agentCapabilities === 'object', 'PROTOCOL_ERROR');
          control.finish({handshake: true, protocolVersion: 1});
        },
        onExit() { guard(false, 'PROTOCOL_ERROR'); },
      });
    } finally { box.cleanup(); }
  }
  async checkRpc() {
    this.ensureEnabled();
    guard(this.getStatus().compatible, 'INTERFACE_UNVERIFIED');
    const box = scratch();
    const timeoutMs = Math.min(15000, this.settings.timeoutMs);
    try {
      return await runChild({exe: this.meta.exe, box, timeoutMs,
        args: agentArgs('omp', 'rpc', box, timeoutMs, 'ephemeral'),
        ...eventReader({mode: 'rpc', requestId: randomUUID(), handshakeOnly: true}),
      });
    } finally { box.cleanup(); }
  }
}
