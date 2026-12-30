// Run after pack.mjs. Use the exact integration-test artifact Cargo reports.
import { execFileSync } from 'node:child_process';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const cwd = resolve(here, '../..');
const cargo = (verb, args) => execFileSync('cargo', [verb, '--locked', ...args, '--message-format=json'], {
  cwd, stdio: ['ignore', 'pipe', 'inherit'], maxBuffer: 32 * 1024 * 1024, encoding: 'utf8',
}).trim().split('\n').map(line => JSON.parse(line)).find(item => item.executable && item.target.name === args.at(-1)).executable;
const binary = cargo('build', ['-p', 'flock-cli', '--bin', 'flock']);
const test = cargo('test', ['--no-run', '-p', 'flock-hub', '--test', 'optional_adapters']);
execFileSync(process.execPath, ['--test', join(here, 'lifecycle.test.mjs')], {
  cwd, stdio: 'inherit', env: { ...process.env, FLOCK_TEST_BINARY: binary, FLOCK_TEST_INTEGRATION: test },
});
