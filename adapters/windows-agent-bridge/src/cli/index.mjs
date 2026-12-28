import {parseArgs, runCommand} from './commands.mjs';
import {guard, safeError} from '../core/errors.mjs';
import {pretty} from '../core/workspace.mjs';
import {createInterface} from 'node:readline/promises';

function display(data, interactive = false) {
  if (data.help) return data.help;
  if (data.operation) {
    const lines = ['Flock Bridge | ' + data.operation];
    for (const row of data.modules) {
      const summary = [row.status, row.version ?? row.cliVersion, row.reason,
        row.http ? 'HTTP ' + row.http : '', row.loopbackOnly ? 'loopback only' : '',
        row.service?.state ? 'service ' + row.service.state : ''].filter(Boolean);
      lines.push('  ' + row.id.padEnd(8) + summary.join(' | '));
      for (const key of ['prompt','rpc','acp','configCheck','healthProbe','api']) {
        const detail = row[key];
        if (detail?.result) lines.push('    ' + key + '  ' + [detail.result, detail.reason, detail.diagnostic].filter(Boolean).join(' | '));
      }
      if (row.reason === 'NO_MODEL' || row.reason === 'LOGIN_REQUIRED') {
        lines.push('    Paused. Handle provider setup privately. This bridge never imports a live profile.');
      }
      if (row.id === 'pi' && row.status === 'blocked') lines.push('    A verified native pi.exe with isolation flags is required. No alias to OMP or herdr.');
      if (row.id === 'hermes' && row.status !== 'disabled') lines.push('    Detection only. No Hermes installation or connection attempted.');
      if (row.id === 'ngrok' && row.status === 'degraded') lines.push('    Check service ownership and 127.0.0.1:4040. Do not start a duplicate agent.');
    }
    return lines.join('\n');
  }
  if (data.steps && data.pausedAt) {
    const lines = ['ngrok setup | ' + (data.dryRun ? 'dry run' : 'workspace files only'),
      'Local Flock ' + data.local.status + ' | ngrok ' + data.ngrok.status + ' | ' + data.service.decision];
    if (!interactive) {
      for (const [i, step] of data.steps.entries()) lines.push('', (i + 1) + '. ' + step.title, '   ' + step.action);
      if (data.service.reviewOnly) lines.push('', 'Standalone review only', ...data.service.reviewOnly);
      if (data.endpoint) lines.push('', 'Endpoint preview', data.endpoint);
    }
    if (data.validation) lines.push('Local ngrok configuration check ' + data.validation.status);
    if (data.endpointFile) lines.push('Wrote ' + data.endpointFile);
    if (data.bundleFile) lines.push('Wrote ' + data.bundleFile);
    if (data.bundle && !interactive) lines.push('Private review only', data.bundle.federation.reviewCommand);
    lines.push('Public HTTPS ' + (data.https.status ?? data.https), 'Manual step pending | ' + data.pausedAt);
    return lines.join('\n');
  }
  if (data.steps) return data.steps.map((step, i) => (i + 1) + '. ' + step).join('\n');
  return pretty(data).trimEnd();
}

async function selectOrigin(step) {
  guard(process.stdin.isTTY && process.stdout.isTTY, 'INVALID_ARGUMENT');
  console.log('\n' + step.title + '\n' + step.action);
  console.log('Only the public HTTPS origin belongs here. Leave blank to pause.');
  const reader = createInterface({input: process.stdin, output: process.stdout, historySize: 0});
  try { return (await reader.question('Public HTTPS origin > ')).trim(); }
  finally { reader.close(); }
}

async function confirm(step, {write, check, endpoint}) {
  guard(process.stdin.isTTY && process.stdout.isTTY, 'INVALID_ARGUMENT');
  console.log('\n' + step.title + '\n' + step.action);
  if (step.id === 'account') console.log(write ? 'This run can create two review files under state/plans, with separate confirmation.' : 'Preview only. No plan files will be written.');
  if (step.id === 'endpoint' && endpoint) {
    console.log(endpoint);
    if (write) console.log('Enter approves writing the new endpoint file after local validation.');
  }
  if (step.id === 'https') console.log(check ? 'Enter approves one HTTPS request to the selected public health URL.' : 'No public request will be made. The HTTPS check is a separate manual step.');
  if (step.id === 'bundle' && write) console.log('Enter approves writing a credential-free, non-deployable review template only.');
  console.log('Press Enter after private review, or Q to pause. Do not type account details.');
  const stdin = process.stdin;
  const raw = stdin.isRaw;
  stdin.setRawMode(true);
  try {
    return await new Promise(resolve => {
      stdin.once('data', bytes => resolve(bytes.length === 1 && (bytes[0] === 13 || bytes[0] === 10)));
      stdin.resume();
    });
  } finally { stdin.setRawMode(raw ?? false); stdin.pause(); }
}

const argv = process.argv.slice(2);
try {
  const options = parseArgs(argv);
  const {exitCode, data} = await runCommand(options, {confirm, selectOrigin});
  console.log(options.json ? pretty(data).trimEnd() : display(data, options.interactive));
  process.exitCode = exitCode;
} catch (err) {
  const safe = safeError(err);
  console.error(argv.includes('--json') ? JSON.stringify({error: safe.toJSON()}) : safe.code + ' | ' + safe.message);
  process.exitCode = 1;
}
