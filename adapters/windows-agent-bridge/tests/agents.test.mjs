import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import {ADAPTER_METHODS, AgentAdapter, requireTask} from '../src/core/adapter.mjs';
import {isolatedEnv, runChild} from '../src/core/child.mjs';
import {agentArgs, cliFeatures} from '../src/core/cli-agent.mjs';
import {BridgeError} from '../src/core/errors.mjs';
import {eventReader} from '../src/core/protocol.mjs';
import {local, scratch} from '../src/core/workspace.mjs';
import {OmpAdapter} from '../src/adapters/omp/index.mjs';
import {PiAdapter} from '../src/adapters/pi/index.mjs';
import {HermesAdapter} from '../src/adapters/hermes/index.mjs';
import {smoke} from '../src/core/smoke.mjs';

const settings = {enabled: true, timeoutMs: 3000};
const absent = {exe: null, command: false, service: false, markers: [], locationsChecked: 12, pids: []};
const code = expected => err => err.code === expected;
const fixture = local('tests/fixtures/protocol-child.mjs');
class TestAgent extends AgentAdapter {
  constructor(behavior, enabled = true) {
    super('omp', {...settings, enabled}, {});
    this.behavior = behavior;
  }
  async probe() { return {status: 'available', canResume: true}; }
  async execute(text, ctx) { return this.behavior(text, ctx); }
}

for (const [id, Type] of [['omp',OmpAdapter],['pi',PiAdapter],['hermes',HermesAdapter]]) {
  test(id + ' implements all operations and reports an absent runtime honestly', async () => {
    const a = new Type(settings, absent);
    assert.ok(ADAPTER_METHODS.every(k => typeof a[k] === 'function'));
    assert.equal((await a.discover()).status, 'not_installed');
    assert.equal((await a.healthCheck()).id, id);
    assert.equal(a.getSessionId(), null);
    await assert.rejects(a.start(), code('NOT_INSTALLED'));
    await assert.rejects(a.sendTask('hello'), code('NOT_STARTED'));
    await assert.rejects(a.receiveReply('unused'), code('NOT_READY'));
    await assert.rejects(a.reconnect(), code('NOT_INSTALLED'));
    await a.stop();
  });
  test(id + ' cannot run if disabled', async () => {
    const a = new Type({enabled: false}, absent);
    for (const fn of ['start','healthCheck','discover','sendTask','receiveReply','reconnect']) {
      await assert.rejects(a[fn](), code('DISABLED'));
    }
  });
}

test('Pi metadata, a terminal manager or an npm directory never become a runnable Pi', async () => {
  const a = new PiAdapter(settings, {...absent, profile: true, herdrPids: [22], ompPackageDir: true, ompManifest: false});
  const s = await a.discover();
  assert.equal(s.status, 'blocked');
  assert.equal(s.standalone, false);
  await assert.rejects(a.start(), code('INTERFACE_UNVERIFIED'));
});

test('Hermes markers and even process evidence remain detection-only', async () => {
  const a = new HermesAdapter(settings, {...absent, command: true, pids: [21], markers: ['profile']});
  const evidence = await a.discover();
  assert.equal(evidence.status, 'blocked');
  assert.equal(evidence.transport, null);
  await assert.rejects(a.start(), code('INTERFACE_UNVERIFIED'));
  await assert.rejects(a.execute(), code('INTERFACE_UNVERIFIED'));
});

test('lifecycle correlates replies once, enforces single-flight and replaces sessions on reconnect', async t => {
  let dir;
  const a = new TestAgent((text, ctx) => { dir = ctx.box.dir; return text.toUpperCase(); });
  t.after(() => a.stop());
  await a.start();
  const old = a.getSessionId();
  const id = await a.sendTask('first', {session: 'new'});
  await assert.rejects(a.sendTask('second'), code('BUSY'));
  await assert.rejects(a.receiveReply('wrong'), code('NOT_READY'));
  assert.deepEqual(await a.receiveReply(id), {id, text: 'FIRST', sessionId: old});
  await assert.rejects(a.receiveReply(id), code('NOT_READY'));
  const resumed = await a.receiveReply(await a.sendTask('second', {session: 'resume'}));
  assert.equal(resumed.sessionId, old);
  assert.ok(fs.existsSync(dir));
  await a.reconnect();
  assert.notEqual(a.getSessionId(), old);
  assert.equal(fs.existsSync(dir), false);
  await assert.rejects(a.sendTask('other', {session: 'resume'}), code('INVALID_ARGUMENT'));
  await assert.rejects(a.sendTask('other', {session: '../foreign'}), code('INVALID_ARGUMENT'));
  await a.stop();
  assert.equal(a.getSessionId(), null);
});

test('stop cancels its own pending task and unblocks the waiter', async () => {
  const a = new TestAgent((text, {signal}) => new Promise((_, reject) => {
    signal.addEventListener('abort', () => reject(new BridgeError('CANCELLED')), {once: true});
  }));
  await a.start();
  const pending = a.receiveReply(await a.sendTask('wait'));
  const outcome = assert.rejects(pending, code('CANCELLED'));
  await a.stop();
  await outcome;
  assert.equal(a.getStatus().status, 'stopped');
});

test('adapter reports structured errors and recovers on subsequent requests', async t => {
  const a = new TestAgent(() => { throw new Error('untrusted-payload'); });
  t.after(() => a.stop());
  await a.start();
  await assert.rejects(a.receiveReply(await a.sendTask('hello')), code('IO_ERROR'));
  assert.equal(a.getStatus().status, 'blocked');
  assert.ok(!JSON.stringify(a.getStatus()).includes('untrusted-payload'));
  a.behavior = () => 'again';
  assert.equal((await a.receiveReply(await a.sendTask('hello'))).text, 'again');
  assert.equal(a.getStatus().status, 'ready');
});

test('the text gate blocks file references, oversized values, controls and sensitive labels', () => {
  for (const v of [null, '   ', '@file.txt', 'a'.repeat(5000), '\u0000', 'Authorization: Bearer', 'password', '/help',' !command','ok\n/other']) {
    assert.throws(() => requireTask(v), code('TASK_REJECTED'));
  }
  requireTask('One non-sensitive question.');
});

test('adapter sends and returns normalized text and rejects standalone controls', async t => {
  let reply = 'first\r\nsecond';
  const agent = new TestAgent(text => {
    assert.equal(text, 'one\ntwo');
    return reply;
  });
  t.after(() => agent.stop());
  await agent.start();
  const exchange = async () => agent.receiveReply(await agent.sendTask('one\r\ntwo'));
  assert.equal((await exchange()).text, 'first\nsecond');
  for (const control of ['\r', '\r\r\n', '\x00', '\t', '\x0b', '\x1b', '\x7f', '\x85']) {
    reply = 'bad' + control;
    await assert.rejects(agent.sendTask(reply), code('TASK_REJECTED'));
    await assert.rejects(exchange(), code('PROTOCOL_ERROR'));
  }
  await assert.rejects(agent.sendTask('one\r\n /command'), code('TASK_REJECTED'));
  reply = 'ok. '.repeat(8192);
  assert.equal((await exchange()).text.length, 32768);
  reply += 'x';
  await assert.rejects(exchange(), code('PROTOCOL_ERROR'));
});

for (const mode of ['json', 'rpc']) test(mode + ' normalizes the actual prompt and joined reply before validation', () => {
  const requestId = 'check';
  const reader = prompt => eventReader({mode, prompt, requestId});
  const r = reader('a\r\nb');
  const sent = [], finished = [];
  const control = {write: v => sent.push(v), finish: v => finished.push(v)};
  const line = m => r.onLine(JSON.stringify(m), control);
  const end = (...parts) => line({type:'agent_end', messages:[{role:'assistant',
    content:parts.map(text => ({type:'text', text}))}]});
  if (mode === 'rpc') {
    line({type:'response', id:r.input.id, command:'get_state', success:true, data:{}});
    assert.deepEqual(sent, [{id:requestId, type:'prompt', message:'a\nb'}]);
    line({type:'response', id:requestId, command:'prompt', success:true});
  } else assert.equal(r.input, 'a\nb');
  for (const bad of ['a\rb', 'a\r', '\x0babc', 'a\x1b', 'a\r\r\n']) {
    assert.throws(() => reader(bad), code('TASK_REJECTED'));
    assert.throws(() => end(bad), code('PROTOCOL_ERROR'));
  }
  end('\r\nfirst\r', '\nsecond\r\n');
  if (mode === 'rpc') {
    line({type:'prompt_result', id:requestId, status:'completed', agentInvoked:true, sessionSettled:true});
    assert.deepEqual(finished, ['\nfirst\nsecond\n']);
  }
  assert.equal(r.onExit(), '\nfirst\nsecond\n');
});

test('isolated child environment uses a private home with fixed search paths and no inherited profile', t => {
  const box = scratch(); t.after(() => box.cleanup());
  const env = isolatedEnv(box);
  for (const key of ['HOME','USERPROFILE','TEMP','TMP','PI_CODING_AGENT_DIR','FLOCK_HOME','APPDATA','LOCALAPPDATA']) {
    assert.ok(env[key].startsWith(box.dir));
  }
  assert.ok(Object.keys(env).every(k => !/proxy|credential|auth|password|token|cookie|api.key/i.test(k)));
  assert.equal(env.PATH.includes(box.work), false);
});

test('OMP argv includes all isolation flags, safe approval, no external session path and no prompt', t => {
  const box = scratch(); t.after(() => box.cleanup());
  for (const mode of ['json','rpc','acp']) {
    const args = agentArgs('omp', mode, box, 9000, 'ephemeral');
    for (const flag of ['--no-session','--no-tools','--no-pty','--no-skills','--no-extensions','--no-context-files',
      '--no-rules','--no-lsp','--untrusted-project','--offline','--approval-mode','always-ask','--cwd']) assert.ok(args.includes(flag));
    assert.equal(args.includes('-p'), mode === 'json');
    assert.equal(args[args.indexOf('--cwd') + 1], box.work);
    assert.ok(!args.includes('--auto-approve'));
  }
  const uuid = 'abcd1234-abcd-1234-abcd-1234567890ab';
  assert.ok(agentArgs('omp','json',box,6000,'new',uuid).includes('--session-id'));
  assert.ok(agentArgs('omp','json',box,6000,'resume',uuid).includes('--resume'));
  assert.throws(() => agentArgs('omp','json',box,6000,'resume','foreign'), code('INVALID_ARGUMENT'));
  assert.throws(() => agentArgs('pi','rpc',box,6000,'ephemeral'), code('INVALID_ARGUMENT'));
});

test('unsupported CLI help cannot promote a binary to a safe task interface', () => {
  assert.equal(cliFeatures('omp','--mode=json --print').compatible, false);
  const sample = '--mode=<value> text json\n--print --no-session --no-tools --no-skills --no-context-files --no-extensions';
  assert.equal(cliFeatures('pi',sample).compatible, true);
  assert.equal(cliFeatures('pi',sample.replace('--no-tools','--no-tools-other')).compatible, false);
});

test('JSON reader ignores prompt echoes, reasoning and partial events, requiring a terminal event', () => {
  const reader = eventReader({mode: 'json', prompt: 'input', requestId: 'a'});
  const line = msg => reader.onLine(JSON.stringify(msg), {});
  line({type: 'message_end', message: {role: 'user', content: [{type: 'text', text: 'input'}]}});
  line({type: 'message_end', message: {role: 'assistant', content: [{type: 'thinking', thinking: 'omit'}, {type: 'text', text: 'answer'}]}});
  assert.throws(reader.onExit, code('PROTOCOL_ERROR'));
  line({type: 'agent_end'});
  assert.equal(reader.onExit(), 'answer');
  assert.throws(() => reader.onLine('bad json', {}), code('PROTOCOL_ERROR'));
  assert.throws(() => line({type: 'error', message: 'No default model'}), code('NO_MODEL'));
});

test('RPC reader requires the correct state and prompt acknowledgements in either event order', () => {
  const reader = eventReader({mode: 'rpc', prompt: 'input', requestId: 'r'});
  const sent = [], answers = [];
  const control = {write: v => sent.push(v), finish: v => answers.push(v)};
  const line = m => reader.onLine(JSON.stringify(m), control);
  const response = {type: 'response', command: 'get_state', success: true, data: {}};
  line({...response, id:'different'});
  assert.equal(sent.length, 0);
  line({...response, id: reader.input.id});
  assert.deepEqual(sent, [{type:'prompt',id:'r',message:'input'}]);
  line({type:'agent_end', messages:[{role:'assistant',content:[{type:'text',text:'ok'}]}]});
  assert.equal(answers.length, 0);
  line({type: 'response', command: 'prompt', id: 'r', success: true});
  assert.equal(answers.length,0);
  line({type:'prompt_result',id:'other',status:'completed',agentInvoked:true,sessionSettled:true});
  assert.equal(answers.length,0);
  line({type:'prompt_result',id:'r',status:'completed',agentInvoked:true,sessionSettled:false});
  assert.equal(answers.length,0);
  line({type:'session_settled'});
  assert.deepEqual(answers, ['ok']);
});

test('nonterminal retries, aborts and provider errors do not become successful RPC replies', () => {
  const r=eventReader({mode:'rpc',prompt:'input',requestId:'id'});
  const ctl={write:()=>{},finish:()=>assert.fail('premature completion')};
  const line=m=>r.onLine(JSON.stringify(m),ctl);
  line({type:'response',id:'id-state',command:'get_state',success:true,data:{}});
  line({type:'response',id:'id',command:'prompt',success:true});
  line({type:'agent_end',yielded:false,messages:[{role:'assistant',stopReason:'error'}]});
  assert.throws(r.onExit,code('PROTOCOL_ERROR'));
  assert.throws(()=>line({type:'prompt_result',id:'id',status:'aborted'}),code('CANCELLED'));
  assert.throws(()=>line({type:'prompt_result',id:'id',status:'error',error:'No default model'}),code('NO_MODEL'));
});

test('RPC accepts a matching result before the terminal assistant event', () => {
  const reader = eventReader({mode:'rpc', prompt:'hello', requestId:'turn'});
  const replies = [];
  const control = {write() {}, finish: value => replies.push(value)};
  const emit = value => reader.onLine(JSON.stringify(value), control);
  emit({type:'response', id:reader.input.id, command:'get_state', success:true, data:{}});
  emit({type:'response', id:'turn', command:'prompt', success:true});
  emit({type:'prompt_result', id:'turn', status:'completed', agentInvoked:true, sessionSettled:true});
  assert.deepEqual(replies, []);
  emit({type:'agent_end', messages:[{role:'assistant', content:[{type:'text',text:'answer'}]}]});
  assert.deepEqual(replies, ['answer']);
});

for (const mode of ['json','rpc','rpc-result-first']) test('synthetic subprocess transport ' + mode, async t => {
  const box = scratch(); t.after(() => box.cleanup());
  const result = await runChild({exe: process.execPath, box, args: [fixture, mode],
    ...eventReader({mode: mode === 'json' ? 'json' : 'rpc', prompt: 'input', requestId: 'req'}), timeoutMs: 5000});
  assert.equal(result, 'fixture answer');
});

test('child exit classification, cancellation, timeout and output limits are bounded', async t => {
  const box = scratch(); t.after(() => box.cleanup());
  const run = (mode, options) => runChild({exe: process.execPath, args: [fixture,mode], box, timeoutMs: 5000, ...options});
  await assert.rejects(run('overflow', {maxBytes: 32}), code('OUTPUT_LIMIT'));
  await assert.rejects(run('failure'), e => e.code === 'NO_MODEL' && e.exitCode === 1 && !JSON.stringify(e).includes('untrusted-payload'));
  await assert.rejects(run('timeout', {timeoutMs: 150}), code('PROCESS_TIMEOUT'));
  const controller = new AbortController();
  const job = run('timeout', {signal: controller.signal});
  controller.abort();
  await assert.rejects(job, code('CANCELLED'));
  await assert.rejects(run('timeout', {signal: controller.signal}), code('CANCELLED'));
  await assert.rejects(runChild({exe:'relative.cmd',box,args:[]}), code('INVALID_ARGUMENT'));
});

test('a missing agent never receives a real smoke pass', async () => {
  const reg = {check: async () => [{id:'hermes',status:'not_installed',reason:'NOT_INSTALLED'}],
    get: () => assert.fail('must never launch Hermes')};
  const [row] = await smoke(reg, ['hermes']);
  assert.equal(row.detection.result, 'not_installed');
  assert.equal(row.prompt.result, 'skipped');
});
