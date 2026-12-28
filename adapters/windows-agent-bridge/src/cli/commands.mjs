import {loadConfig, toggle} from '../config/index.mjs';
import {MODULES, publicOrigin} from '../config/schema.mjs';
import {buildRegistry} from '../core/app.mjs';
import {guard} from '../core/errors.mjs';
import {smoke} from '../core/smoke.mjs';
import {saveRuntime} from '../state/index.mjs';
import {cloudBundle, writeBundle} from '../ngrok/bundle.mjs';
import {verifyHttps} from '../ngrok/health.mjs';
import {wizard} from '../ngrok/wizard.mjs';

export const HELP = [
  'Flock Bridge | Node 24 on Windows | adapters/windows-agent-bridge',
  '  status [module]                  Inspect applications and loopback health',
  '  doctor [module]                  Diagnose and save sanitized local state',
  '  health [module]                  Check Flock by default',
  '  smoke [module]                   Run real, isolated probes',
  '  enable <module> | disable <module>   Update only the bridge local file',
  '  ngrok-wizard [--url HTTPS_ORIGIN] [--interactive] [--dry-run | --write] [--check-https]',
  '  verify-https --url HTTPS_ORIGIN  Check a reviewed public origin against local Flock',
  '  cloud-bundle --url HTTPS_ORIGIN [--dry-run | --write]',
  '  rollback-plan                     Show manual recovery steps',
  '  help',
  'Modules are flock, omp, pi, hermes and ngrok. Add --json for structured results.',
  'Use only an assigned public ngrok origin. Never supply private account data.',
  'No command installs software, changes service state, registers peers or opens a tunnel.',
].join('\n');

export const ROLLBACK = Object.freeze([
  'Stop this bridge and its own clients. Never terminate a pre-existing agent or service.',
  'Disable individual modules or move config/flock-bridge.local.json aside to restore the template.',
  'Archive only bridge-owned plans and runtime state if needed. Keep the development checkpoint.',
  'If you manually registered a new CloudPull peer, remove only its room opt-in, revoke its grant and undo that registration privately.',
  'Restore only the external URL and settings that you changed after checking for newer changes.',
  'Only for a service you separately created and verified as dedicated, review ngrok service stop and ngrok service uninstall. Leave the existing service alone.',
  'Re-run health and status. Review docs/known-limitations-and-rollback.md before removing any bridge files.',
]);

const known = {
  help: [], status: [], doctor: [], health: [], smoke: [], enable: [], disable: [],
  'ngrok-wizard': ['--interactive','--url','--write','--dry-run','--check-https'],
  'cloud-bundle': ['--url','--dry-run','--write'], 'verify-https': ['--url'], 'rollback-plan': [],
};
export function parseArgs(argv) {
  const [raw = 'help', ...args] = argv;
  const command = ['-h','--help'].includes(raw) ? 'help' : raw;
  guard(Object.hasOwn(known, command), 'INVALID_ARGUMENT');
  const flags = new Set();
  let module, url;
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg.startsWith('-')) {
      guard((arg === '--json' || known[command].includes(arg)) && !flags.has(arg), 'INVALID_ARGUMENT');
      flags.add(arg);
      if (arg === '--url') url = publicOrigin(args[++i]);
    } else {
      guard(['status','doctor','health','smoke','enable','disable'].includes(command)
        && !module && MODULES.includes(arg), 'INVALID_ARGUMENT');
      module = arg;
    }
  }
  guard(!(['enable','disable'].includes(command) && !module), 'INVALID_ARGUMENT');
  guard(!(flags.has('--write') && flags.has('--dry-run')), 'INVALID_ARGUMENT');
  guard(!(flags.has('--interactive') && flags.has('--json')), 'INVALID_ARGUMENT');
  guard(!(flags.has('--check-https') && flags.has('--dry-run')), 'INVALID_ARGUMENT');
  return {command, module, url, json: flags.has('--json'), interactive: flags.has('--interactive'),
    write: flags.has('--write'), check: flags.has('--check-https')};
}

export async function runCommand(options, {confirm, selectOrigin, config = loadConfig, makeRegistry = buildRegistry, save = saveRuntime} = {}) {
  const {command, module} = options;
  if (command === 'help') return {exitCode: 0, data: {help: HELP}};
  if (command === 'rollback-plan') return {exitCode: 0, data: {steps: ROLLBACK}};
  if (['enable','disable'].includes(command)) {
    return {exitCode: 0, data: toggle(module, command === 'enable')};
  }
  const cfg = config();
  if (['ngrok-wizard','cloud-bundle','verify-https'].includes(command)) {
    guard(cfg.modules.ngrok.enabled && cfg.modules.flock.enabled, 'DISABLED');
    const origin = options.url ?? cfg.modules.ngrok.url;
    if (command === 'verify-https') publicOrigin(origin);
    if (command === 'cloud-bundle') {
      const data = {dryRun: !options.write, bundle: cloudBundle(origin)};
      if (options.write) data.file = writeBundle(origin);
      return {exitCode: 0, data};
    }
    if (options.interactive) guard(typeof confirm === 'function', 'INVALID_ARGUMENT');
    const registry = await makeRegistry(cfg, command === 'ngrok-wizard' ? ['flock','ngrok'] : ['flock']);
    try {
      const flock = registry.get('flock');
      if (command === 'verify-https') {
        const data = await verifyHttps(origin, flock);
        return {exitCode: data.status === 'verified' ? 0 : 2, data};
      }
      const data = await wizard({ngrok: registry.get('ngrok'), flock, origin, write: options.write,
        check: options.check, confirm: options.interactive ? confirm : undefined,
        selectOrigin: options.interactive ? selectOrigin : undefined});
      return {exitCode: (options.check && data.https?.status !== 'verified') || (options.interactive && data.pausedAt !== 'manual_registration') ? 2 : 0, data};
    } finally { await registry.stop(); }
  }
  const ids = module ? [module] : command === 'health' ? ['flock'] : MODULES;
  const registry = await makeRegistry(cfg, ids);
  try {
    const rows = command === 'smoke' ? await smoke(registry, ids) : await registry.check(ids);
    if (command !== 'status') save(command, rows);
    const issues = rows.some(r => !['healthy','available','passed','disabled'].includes(r.status));
    const allDisabled = rows.every(r => r.status === 'disabled');
    const exitCode = command === 'status' ? 0 : (issues || allDisabled) ? 2 : 0;
    return {exitCode, data: {operation: command, modules: rows}};
  } finally { await registry.stop(); }
}
