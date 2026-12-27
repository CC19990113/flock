// Regenerate only bridge-owned evidence. No public request, registration, service
// operation or real user profile is needed. The final smoke is intentionally last.
import fs from 'node:fs';
import {spawnSync} from 'node:child_process';
import {isolatedEnv} from '../src/core/child.mjs';
import {guard, safeError} from '../src/core/errors.mjs';
import {ADAPTER_PATH, pretty, ROOT, scratch} from '../src/core/workspace.mjs';
import {CHECK_ORIGIN} from '../src/core/smoke.mjs';
import {loadConfig} from '../src/config/index.mjs';
import {MODULES} from '../src/config/schema.mjs';
import {checkpointRow} from '../src/state/index.mjs';
import {recordVerification} from '../src/state/development.mjs';

function run(args, {input, expected = [0]} = {}) {
  const box = scratch();
  try {
    const env = isolatedEnv(box);
    // Only the metadata scanner uses these public roots. The CLI itself then
    // gives every external program a separate private home and short PATH.
    for (const key of ['USERPROFILE','LOCALAPPDATA','APPDATA']) env[key] = process.env[key];
    env.PATH += ';' + (process.env.PATH ?? '').split(';').filter(p => /^[a-z]:\\[\w .()\\-]+$/i.test(p)).join(';');
    const proc = spawnSync(process.execPath, args, {
      env, input, encoding: 'utf8', cwd: ROOT, windowsHide: true, shell: false,
      timeout: 240000, maxBuffer: 2_000_000,
    });
    guard(expected.includes(proc.status), 'PROCESS_FAILED');
    return {exitCode: proc.status, text: proc.stdout.trimEnd()};
  } finally { box.cleanup(); }
}
function cli(args, expected) {
  const r = run(['src/cli/index.mjs', ...args, '--json'], {expected});
  return {exitCode: r.exitCode, data: JSON.parse(r.text)};
}

function testSummary() {
  const tests = fs.readdirSync(ROOT + '/tests')
    .filter(name => /^[a-z-]+\.test\.mjs$/.test(name)).sort().map(f => 'tests/' + f);
  guard(tests.length > 0, 'IO_ERROR');
  const r = run(['--test','--test-reporter=tap', ...tests]);
  const lines = r.text.split(/\r?\n/).filter(s => /^# (tests|suites|pass|fail|cancelled|skipped|todo|duration_ms) [\d.]+$/.test(s));
  const counts = Object.fromEntries(lines.map(s => s.split(' ').slice(1)).map(([key,n]) => [key,Number(n)]));
  guard(counts.tests > 0 && counts.tests === counts.pass && counts.fail === 0, 'PROTOCOL_ERROR');
  return {command: 'node.exe --test --test-reporter=tap ' + tests.join(' '), exitCode: r.exitCode, counts, lines};
}

function liveMcp() {
  const messages = [
    {jsonrpc:'2.0',id:1,method:'initialize',params:{protocolVersion:'2024-11-05',capabilities:{},clientInfo:{name:'bridge-check',version:'1'}}},
    {jsonrpc:'2.0',method:'notifications/initialized'},
    {jsonrpc:'2.0',id:2,method:'tools/list'},
    {jsonrpc:'2.0',id:3,method:'tools/call',params:{name:'flock_bridge_health',arguments:{}}},
  ];
  const r = run(['src/cli/mcp-stdio.mjs'], {input:messages.map(m=>JSON.stringify(m)).join('\n')+'\n'});
  const frames = r.text.split(/\r?\n/).map(s=>JSON.parse(s));
  guard(frames.length === 3 && frames[0].result.protocolVersion === '2024-11-05'
    && frames[1].result.tools.length === 1 && frames[1].result.tools[0].name === 'flock_bridge_health'
    && frames[2].result.isError === false, 'PROTOCOL_ERROR');
  const rows = JSON.parse(frames[2].result.content[0].text);
  guard(rows.length === MODULES.length && rows.every(row => MODULES.includes(row.id)), 'PROTOCOL_ERROR');
  return {exitCode:r.exitCode, protocol:'2024-11-05', tools:['flock_bridge_health'],
    returned:rows.map(checkpointRow).map(({id,status})=>({id,status}))};
}

function report(evidence) {
  const {time, tests, commands, mcp, health, smoke, wizard} = evidence;
  const lines = [
    '# Verification report', '',
    'Captured ' + time + ' with Node ' + process.version + ' in `' + ADAPTER_PATH + '/`. Run `node.exe scripts/verify.mjs --record` from that directory to refresh this report. ' +
    'The verification process uses no live account profile for agent calls and makes no public tunnel request.', '',
    '## Automated tests', '',
    'The suite uses built-in Node tests. Synthetic JSON and RPC fixtures exercise success, failures and cancellation. ' +
    'The HTTPS tests inject transport results. Neither is counted as a live model or public HTTPS success.', '',
    '```text', tests.command, ...tests.lines, 'exit ' + tests.exitCode, '```', '',
    '## Live command results', '',
    '| Command | Exit |', '| --- | ---: |',
    ...commands.map(x => '| `' + x.command + '` | ' + x.exitCode + ' |'), '',
    'An inventory can succeed while modules are unavailable. Exit 2 on doctor or smoke preserves incomplete or blocked results. ' +
    'The CLI reports only selected metadata and fixed error categories. The following are the exact structured health and smoke outputs. ' +
    'Raw third-party stderr, API bodies, session data and configuration files are excluded.', '',
    '### Loopback health', '', '```json', pretty(health.data).trimEnd(), '```', '',
    '### Module smoke', '', '```json', pretty(smoke.data).trimEnd(), '```', '',
    'The OMP test starts the installed executable with separate empty profiles for ACP initialize, RPC get_state and the print task. ' +
    'The task requests exactly `FLOCK_BRIDGE_OK` with no tools. A handshake alone cannot pass the prompt. ' +
    'Pi requires a distinct executable and confinement flags. Hermes only performs metadata checks. ' +
    'No response from either agent is invented.', '',
    '### Local MCP integration', '',
    'The verifier sent initialize, notifications/initialized, tools/list and tools/call to the real stdio server. ' +
    'This is a local transport check with no registration in Flock. The response summary follows.', '',
    '```json', pretty(mcp).trimEnd(), '```', '',
    '### ngrok and CloudPull', '',
    'The config check below uses a disposable v3 YAML file when the ngrok CLI is available. The syntax-only hostname ' +
    '`' + CHECK_ORIGIN + '` was never contacted and is not an assignment. The plan summary follows.', '',
    '```json', pretty(wizard).trimEnd(), '```', '',
    'The generic deny policy also received `status: valid` from the ngrok traffic policy validator during development. ' +
    'Neither a running Windows service nor successful syntax validation establishes public connectivity.', '',
    '## Original verification host', '',
    'The original Windows 11 host ran Node v24.19.0 and Flock 0.3.6. Hermes was not installed and was not downloaded (`NOT_INSTALLED`). Its module provides read-only detection and the adapter interface only. See the [inventory](inventory.md) for scope.', '',
    'The following checks were recorded separately during development and are not repeated by the verifier.', '',
    '- `flock peers` with an empty private configuration returned HTTP 401 and exited 1. No authenticated peer access was attempted.',
    '- The .cmd and PowerShell wrappers disabled and re-enabled the Hermes module. Status returned `disabled` in between. The temporary local file matched the original template after restoration and was removed.',
    '- Interactive preview accepted the test URL and stopped at the private storage gate on Q. No account value was entered.',
    '- A workspace-only write produced the exact endpoint and CloudPull review files. A duplicate write returned `ALREADY_EXISTS`. Only these known test files were removed after exact comparisons.',
    '- Public HTTPS, CloudPull enrollment, room delivery, account setup, provider-backed tasks and service changes remain outside the passing claims. See [limitations and rollback](known-limitations-and-rollback.md).', '',
  ];
  return lines.join('\n');
}

function main() {
  const args = process.argv.slice(2);
  guard(!args.length || (args.length === 1 && args[0] === '--record'), 'INVALID_ARGUMENT');
  const cfg = loadConfig();
  guard(MODULES.every(id => cfg.modules[id].enabled), 'DISABLED');
  const tests = testSummary();
  console.log('Automated tests passed', tests.counts.pass);
  const commands = [];
  function check(args, expected = [0]) {
    const result = cli(args, expected);
    const command = 'node.exe src/cli/index.mjs ' + args.join(' ') + ' --json';
    commands.push({command, exitCode:result.exitCode});
    console.log(command, 'exit', result.exitCode);
    return result;
  }
  check(['status']);
  check(['doctor'], [0,2]);
  const health = check(['health'], [0,2]);
  const guide = check(['ngrok-wizard','--dry-run','--url',CHECK_ORIGIN]).data;
  guard(guide.dryRun && guide.changesSystem === false && guide.https === 'not_checked', 'PROTOCOL_ERROR');
  const cloud = check(['cloud-bundle','--dry-run','--url',CHECK_ORIGIN]).data;
  guard(cloud.dryRun && !cloud.bundle.deployable && cloud.bundle.grant.scopes.join(',') === 'cloud:inbox,cloud:reply', 'PROTOCOL_ERROR');
  check(['rollback-plan']);
  const wizard = {configCheck:guide.validation,serviceDecision:guide.service.decision,changesSystem:guide.changesSystem,
    https:guide.https,cloudPeer:{deployable:cloud.bundle.deployable,scopes:cloud.bundle.grant.scopes}};
  const mcp = liveMcp();
  console.log('Local MCP exchange passed');
  const smoke = check(['smoke'], [0,2]);
  const time = new Date().toISOString();
  const evidence = {time, tests, commands, health, smoke, mcp, wizard};
  if (args.includes('--record')) {
    recordVerification(evidence, report(evidence));
    console.log('Recorded docs/verification-report.md and state/dev-checkpoint.json');
  }
  process.exitCode = smoke.exitCode || health.exitCode;
}
try { main(); }
catch (err) { console.error(safeError(err).code); process.exitCode = 1; }
