import test from 'node:test';
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {parseArgs, runCommand, ROLLBACK} from '../src/cli/commands.mjs';
import {ROOT, local, readSmall, scratch} from '../src/core/workspace.mjs';
import {isolatedEnv} from '../src/core/child.mjs';
import {parseConfig} from '../src/config/index.mjs';
import {MODULES} from '../src/config/schema.mjs';
import {createMcpSession} from '../src/core/mcp.mjs';

const template = () => parseConfig(readSmall('config/flock-bridge.template.json'));
const url = 'https://flock-bridge-check.ngrok-free.app';
const init = {jsonrpc:'2.0',id:1,method:'initialize',params:{protocolVersion:'2024-11-05',capabilities:{},clientInfo:{name:'fixture',version:'1'}}};
const ready = {jsonrpc:'2.0',method:'notifications/initialized'};
const list = {jsonrpc:'2.0',id:2,method:'tools/list',params:{}};
const call = (name,args) => ({jsonrpc:'2.0',id:3,method:'tools/call',params:{name,arguments:args}});

function isolatedNode(t, file, args, input = '') {
  const box = scratch(); t.after(() => box.cleanup());
  return spawnSync(process.execPath, [local(file), ...args], {
    env: isolatedEnv(box), cwd: box.work, windowsHide: true, input, encoding:'utf8', timeout:8000,
  });
}

test('CLI parses named commands, module selection and mutually exclusive options', () => {
  for (const cmd of ['status','doctor','health','smoke','rollback-plan','help']) assert.equal(parseArgs([cmd]).command,cmd);
  for (const id of MODULES) assert.equal(parseArgs(['enable',id]).module,id);
  for (const args of [[],['help','--json'],['ngrok-wizard','--dry-run'],['cloud-bundle','--write','--url',url]]) assert.ok(parseArgs(args));
  for (const args of [['enable'],['disabled','pi'],['ngrok-wizard','--json','--interactive'],
    ['ngrok-wizard','--dry-run','--check-https'],['cloud-bundle','--dry-run','--write'],
    ['smoke','--json','--json'],['status','unknown'],['doctor','omp','pi'],['status','--url',url],
    ['verify-https','--url','http://example.com'],['ngrok-wizard','--url'],['help','invalid'],
    ['smoke','--resume','other'],['ngrok-wizard','--install']]) assert.throws(()=>parseArgs(args));
});

test('CLI never reflects invalid arguments in terminal errors', t => {
  const proc=isolatedNode(t,'src/cli/index.mjs',['status','untrusted-payload','--json']);
  assert.equal(proc.status,1);
  assert.equal(proc.stdout,'');
  assert.equal(proc.stderr.includes('untrusted-payload'),false);
  assert.equal(JSON.parse(proc.stderr).error.code,'INVALID_ARGUMENT');
});

test('CLI health defaults to Flock and persists only non-status checks', async () => {
  const stored=[];
  let stopped=0;
  const opts={config:template,save:(operation,rows)=>stored.push({operation,rows}),makeRegistry:async(cfg,ids)=>({
    check:async()=>ids.map(id=>({id,status:id==='flock'?'healthy':'blocked'})),stop:async()=>stopped++,
  })};
  assert.equal((await runCommand(parseArgs(['health']),opts)).exitCode,0);
  assert.equal((await runCommand(parseArgs(['status']),opts)).exitCode,0);
  assert.equal((await runCommand(parseArgs(['doctor']),opts)).exitCode,2);
  assert.equal((await runCommand(parseArgs(['smoke','flock']),opts)).exitCode,2);
  const healthy = {id:'flock',status:'healthy'};
  assert.deepEqual(stored, [
    {operation:'health',rows:[healthy]},
    {operation:'doctor',rows:MODULES.map(id=>id==='flock'?healthy:{id,status:'blocked'})},
    {operation:'smoke',rows:[{id:'flock',status:'blocked',reason:'HEALTH_UNVERIFIED',healthProbe:{result:'blocked'}}]},
  ]);
  assert.equal(stopped,4);
});

test('disabled checks cannot claim a pass or reach an external endpoint', async () => {
  const cfg=template();
  for (const m of Object.values(cfg.modules)) m.enabled=false;
  for (const cmd of ['smoke','health','doctor']) {
    const out=await runCommand(parseArgs([cmd]),{config:()=>cfg,save:()=>{}});
    assert.ok(out.data.modules.every(m=>m.status==='disabled'));
    assert.equal(out.exitCode,2);
  }
  for (const cmd of ['ngrok-wizard','cloud-bundle','verify-https']) {
    await assert.rejects(runCommand(parseArgs([cmd,'--url',url]),{config:()=>cfg,
      makeRegistry:()=>assert.fail('must not start inspection')}),{code:'DISABLED'});
  }
});

test('bundle default and rollback are local dry-run plans without live discovery',async () => {
  const opts={config:template,makeRegistry:()=>assert.fail('no adapter registration')};
  const out=await runCommand(parseArgs(['cloud-bundle','--url',url]),opts);
  assert.equal(out.data.dryRun,true);
  assert.equal(out.data.bundle.deployable,false);
  assert.ok(!out.data.file);
  assert.equal((await runCommand(parseArgs(['rollback-plan']),opts)).data.steps,ROLLBACK);
});

test('CLI launches via a Node process from another cwd without writing an endpoint', t => {
  const output=isolatedNode(t,'src/cli/index.mjs',['cloud-bundle','--url',url,'--dry-run','--json']);
  assert.equal(output.status,0);
  const data=JSON.parse(output.stdout);
  assert.equal(data.bundle.baseUrl,url);
  assert.equal(data.dryRun,true);
  assert.equal(output.stderr,'');
});

test('native Flock MCP server template has no caller permissions or task capability', () => {
  const template=JSON.parse(readSmall('config/flock-mcp.template.json'));
  assert.equal(template.transport.type,'stdio');
  assert.deepEqual(template.enabled_peers,[]);
  assert.deepEqual(template.transport.env,{});
  assert.equal(template.transport.args.length,1);
  assert.equal(template.transport.args[0].replace('<ADAPTER_ROOT>',()=>ROOT),local('src/cli/mcp-stdio.mjs'));
  assert.equal(template.keep_alive,false);
});

test('MCP initialization and tool listing match Flock 0.3.6 over an actual child stdio pipe',t=>{
  const payload=[init,ready,list,call('flock_bridge_omp',{text:'blocked'})].map(x=>JSON.stringify(x)).join('\n')+'\n';
  const proc=isolatedNode(t,'src/cli/mcp-stdio.mjs',[],payload);
  assert.equal(proc.status,0);
  assert.equal(proc.stderr,'');
  const messages=proc.stdout.trim().split('\n').map(s=>JSON.parse(s));
  assert.equal(messages.length,3);
  assert.equal(messages[0].result.protocolVersion,'2024-11-05');
  assert.deepEqual(messages[1].result.tools.map(t=>t.name),['flock_bridge_health']);
  assert.equal(messages[2].result.isError,true);
  assert.ok(messages[2].result.content[0].text.includes('DISABLED'));
});

test('MCP rejects malformed framing and never emits uncontrolled input', t=>{
  const proc=isolatedNode(t,'src/cli/mcp-stdio.mjs',[],'{untrusted-payload\n');
  assert.equal(JSON.parse(proc.stdout).error.code,-32700);
  assert.equal(proc.stdout.includes('untrusted-payload'),false);
  const over=isolatedNode(t,'src/cli/mcp-stdio.mjs',[],'q'.repeat(16384));
  assert.equal(over.status,1);
  assert.equal(over.stdout,'');
});

test('MCP requires initialization and caller opt-in, then rechecks the configuration on every request',async()=>{
  const cfg=template();
  let count=0;
  const makeRegistry=async (config,ids)=>{
    assert.deepEqual(ids,['omp']);
    count++;
    return {get:()=>({start:async()=>{},sendTask:async()=>7,receiveReply:async id=>({text:'fixture '+id})}),stop:async()=>{}};
  };
  const session=createMcpSession({agent:'omp',config:()=>cfg,makeRegistry});
  assert.equal((await session(list)).error.code,-32002);
  assert.equal((await session(init)).id,1);
  assert.equal((await session(list)).error.code,-32002);
  assert.equal(await session(ready),null);
  assert.deepEqual((await session(list)).result.tools.map(t=>t.name),['flock_bridge_health','flock_bridge_omp']);
  for(const bad of [call('flock_bridge_pi',{text:'hi'}),call('flock_bridge_omp',{text:'@file'}),
    call('flock_bridge_omp',{text:'x',cwd:'other'}),call('flock_bridge_omp',{text:'x',session:'foreign'})]){
    assert.equal((await session(bad)).result.isError,true);
  }
  assert.equal(count,0);
  const good=await session(call('flock_bridge_omp',{text:'hello'}));
  assert.equal(good.result.content[0].text,'fixture 7');
  cfg.modules.omp.enabled=false;
  assert.equal((await session(call('flock_bridge_omp',{text:'no'}))).result.isError,true);
  assert.equal(count,1);
  cfg.modules.flock.enabled=false;
  assert.deepEqual((await session(list)).result.tools,[]);
  assert.throws(()=>createMcpSession({agent:'hermes'}),{code:'INVALID_ARGUMENT'});
});

test('MCP validates exactly the forwarded text with separate task and reply limits', async () => {
  const sent = [];
  let answer = 'abc\r\n'.repeat(8192);
  const session = createMcpSession({agent:'omp', config:template, makeRegistry:async () => ({
    get:() => ({start:async () => {}, sendTask:async text => sent.push(text), receiveReply:async () => ({text:answer})}),
    stop:async () => {},
  })});
  await session(init);
  await session(ready);
  const submit = async text => (await session(call('flock_bridge_omp', {text}))).result;
  const prompt = 'abc\r\n'.repeat(1024);
  const good = await submit(prompt);
  assert.equal(good.isError, false);
  assert.equal(good.content[0].text, 'abc\n'.repeat(8192));
  for (const bad of [prompt + 'x', 'a\rb', 'b\r', 'a\r\r\n', 'b\x1b', 'a\r\n!run']) {
    assert.equal((await submit(bad)).isError, true);
  }
  assert.deepEqual(sent, ['abc\n'.repeat(1024)]);
  for (const invalid of [answer + 'x', 'a\rb', 'b\r', 'a\r\r\n', 'a\x0b', 'a\r\n@file']) {
    answer = invalid;
    assert.equal((await submit('hello')).isError, true);
  }
});

test('health-only MCP output drops prompt, paths and other module internals',async()=>{
  const session=createMcpSession({config:template,makeRegistry:async()=>({
    check:async()=>[{id:'omp',status:'available',raw:'untrusted-payload',pids:[1234]}],stop:async()=>{}})});
  await session(init); await session(ready);
  const response=await session(call('flock_bridge_health',{}));
  assert.deepEqual(JSON.parse(response.result.content[0].text),[{id:'omp',status:'available',processCount:1}]);
  assert.equal((await session({jsonrpc:'2.0',method:'other',id:5})).error.code,-32601);
});
