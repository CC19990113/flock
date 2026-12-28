import fs from 'node:fs';
import path from 'node:path';
import {SECURITY} from '../config/schema.mjs';
import {guard} from '../core/errors.mjs';
import {ADAPTER_PATH, ROOT, atomicWrite, local, pretty, readSmall} from '../core/workspace.mjs';

// A fixed manifest avoids walking unrelated directories or including a user's
// local override, review plans or scratch files in the evidence.
export function projectFiles() {
  const group = (prefix, names) => names.split(' ').map(name => prefix + '/' + name);
  const files = [
    'README.md',
    ...group('config', '.gitignore flock-bridge.schema.json flock-bridge.template.json flock-mcp.template.json'),
    ...group('docs', 'architecture.md inventory.md known-limitations-and-rollback.md ngrok-guide.md verification-report.md'),
    ...group('scripts', 'flock-bridge.cmd flock-bridge.ps1 inspect.ps1 test.ps1 verify.mjs'),
    ...group('src/adapters', 'hermes/index.mjs omp/index.mjs pi/index.mjs'),
    ...group('src/cli', 'commands.mjs index.mjs mcp-stdio.mjs'),
    ...group('src/config', 'index.mjs schema.mjs'),
    ...group('src/core', 'adapter.mjs app.mjs child.mjs cli-agent.mjs discovery.mjs errors.mjs flock.mjs http.mjs mcp.mjs protocol.mjs registry.mjs smoke.mjs workspace.mjs'),
    ...group('src/ngrok', 'bundle.mjs config.mjs health.mjs service.mjs wizard.mjs'),
    ...group('src/state', 'development.mjs index.mjs'),
    ...group('state', '.gitignore dev-checkpoint.json'),
    ...group('tests', 'agents.test.mjs artifacts.test.mjs cli-mcp.test.mjs config.test.mjs fixtures/protocol-child.mjs ngrok.test.mjs transport.test.mjs'),
  ];
  for (const file of files) {
    const filename = file === 'README.md' ? path.join(ROOT, file) : local(file);
    guard(fs.lstatSync(filename, {throwIfNoEntry: false})?.isFile(), 'IO_ERROR');
  }
  return files;
}

export function recordVerification(evidence, report) {
  const file = 'state/dev-checkpoint.json';
  const previous = JSON.parse(readSmall(file, 131072));
  guard(previous.schemaVersion === 1 && previous.workspace === ADAPTER_PATH && Array.isArray(previous.completed), 'CONFIG_INVALID');
  const files = projectFiles();
  const pending = evidence.smoke.data.modules
    .filter(row => !['passed','healthy','disabled'].includes(row.status))
    .map(({id,status,reason}) => ({id,status,reason}));
  const progress = {
    ...previous,
    updatedAt: evidence.time,
    phase: pending.length ? 'verified_with_limitations' : 'local_verification_complete',
    protections: SECURITY,
    completed: [...new Set([...previous.completed,
      'Automated suite, live CLI and real MCP verification recorded',
      'Guides, JSON Schema and project manifest checked',
      'Reviewed CloudPull scope and two-hop request/reply ceiling against Flock 0.3.6',
    ])],
    next: [],
    pending,
    manualOnly: ['Account and domain ownership', 'Private access setup', 'Review the existing Windows service',
      'Public HTTPS verification', 'Flock registration, CloudPull identity grant and room consent'],
    systemChanges: {registeredPeers:false, changedServices:false, changedDaemon:false,
      installedAgents:false, publicEndpointStarted:false, liveProfileImported:false},
    fileCount: files.length,
    files,
    evidence,
  };
  atomicWrite('docs/verification-report.md', report);
  atomicWrite(file, pretty(progress));
}
