import {AgentAdapter} from './adapter.mjs';
import {binaryVersion} from './discovery.mjs';
import {runChild} from './child.mjs';
import {eventReader} from './protocol.mjs';
import {scratch} from './workspace.mjs';
import {guard} from './errors.mjs';

const common = ['--no-tools','--no-skills','--no-extensions','--no-context-files'];
const ompOnly = ['--offline','--no-pty','--no-rules','--no-lsp','--no-title','--untrusted-project'];

export function cliFeatures(id, text) {
  const flags = new Set(text.match(/--[a-z][a-z-]+/g) ?? []);
  const modes = text.split(/\r?\n/).find(line => /^\s*--mode\b/.test(line)) ?? '';
  const required = [...common, '--no-session','--mode','--print'];
  if (id === 'omp') required.push(...ompOnly, '--cwd','--approval-mode','--no-ui','--max-time');
  return {
    compatible: required.every(k => flags.has(k)) && /\bjson\b/.test(modes)
      && (id !== 'omp' || (/\brpc\b/.test(modes) && text.includes('always-ask'))),
    canResume: id === 'omp' && ['--session-id','--session-dir','--resume'].every(k => flags.has(k)),
    canAcp: /\bacp\b/.test(modes) || /^\s*acp\s+/m.test(text),
  };
}

export function agentArgs(id, mode, box, timeoutMs, session, sessionId) {
  guard((id === 'omp' && ['json','rpc','acp'].includes(mode)) || (id === 'pi' && mode === 'json'), 'INVALID_ARGUMENT');
  const args = ['--mode', mode, ...common];
  if (mode === 'json') args.push('-p');
  if (id === 'omp') {
    args.push(...ompOnly, '--approval-mode','always-ask','--cwd', box.work,
      '--max-time', String(Math.max(1, Math.floor(timeoutMs / 1000) - 1)));
    if (mode === 'rpc') args.push('--no-ui');
  }
  if (session === 'ephemeral') args.push('--no-session');
  else {
    guard(id === 'omp' && ['new','resume'].includes(session) &&
      /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(sessionId), 'INVALID_ARGUMENT');
    args.push('--session-dir', box.sessions, session === 'new' ? '--session-id' : '--resume', sessionId);
  }
  return args;
}

export class CliAgent extends AgentAdapter {
  async inspectBinary() {
    const {exe, pids} = this.meta;
    if (!exe) return {status: 'not_installed', reason: 'NOT_INSTALLED', pids};
    const version = await binaryVersion(this.id, exe);
    const box = scratch();
    try {
      const features = await runChild({exe, box, agent: this.id, args: ['--help'],
        onExit: help => cliFeatures(this.id, help)});
      const result = {version, pids, ...features, mode: this.settings.mode ?? 'json'};
      return features.compatible ? {...result, status: 'available'}
        : {...result, status: 'blocked', reason: 'INTERFACE_UNVERIFIED'};
    } finally { box.cleanup(); }
  }
  async execute(text, {box, signal, session, sessionId}) {
    const {mode = 'json', timeoutMs} = this.settings;
    return runChild({exe: this.meta.exe, box, agent: this.id, signal, timeoutMs,
      args: agentArgs(this.id, mode, box, timeoutMs, session, sessionId),
      ...eventReader({mode, prompt: text, requestId: sessionId}),
    });
  }
}
