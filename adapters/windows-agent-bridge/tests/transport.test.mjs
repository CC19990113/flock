import test from 'node:test';
import assert from 'node:assert/strict';
import {EventEmitter} from 'node:events';
import {PassThrough} from 'node:stream';
import {mkdtempSync, rmSync, symlinkSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import http from 'node:http';
import https from 'node:https';
import {localHealth, publicHealth, agentApi} from '../src/core/http.mjs';
import {smoke, PROBE_TEXT, CHECK_ORIGIN} from '../src/core/smoke.mjs';
import {BridgeError} from '../src/core/errors.mjs';
import {inspect, binaryVersion, discoveryPath} from '../src/core/discovery.mjs';
import {AgentAdapter} from '../src/core/adapter.mjs';
import {runChild} from '../src/core/child.mjs';
import {scratch} from '../src/core/workspace.mjs';
import {classifyExit} from '../src/core/child.mjs';
import {buildRegistry} from '../src/core/app.mjs';
import {parseConfig} from '../src/config/index.mjs';
import {readSmall} from '../src/core/workspace.mjs';

const payload = {ok:true,version:'0.4.0-beta.5+build.1',pid:232,paused:false};
function mockGet(t, client, {status=200, type='application/json', body=JSON.stringify(payload), error}={}) {
  const calls=[];
  t.mock.method(client,'get',(url,options,callback)=>{
    const request=new EventEmitter();
    request.destroy=()=>{};
    const response=new PassThrough();
    response.statusCode=status;
    response.headers={'content-type':type};
    calls.push({url,options,response});
    queueMicrotask(()=>{
      if (error) return request.emit('error',Object.assign(new Error('fixture'),{code:error}));
      callback(response);
      if (!response.destroyed) response.end(body);
    });
    return request;
  });
  return calls;
}

test('local Flock GET has the exact passive URL and no user-provided headers',async t=>{
  const calls=mockGet(t,http);
  assert.deepEqual(await localHealth(),{status:200,json:true,health:payload});
  assert.equal(calls.length,1);
  assert.equal(calls[0].url,'http://127.0.0.1:47200/healthz');
  assert.deepEqual(Object.keys(calls[0].options.headers).sort(),['Accept','User-Agent','x-flock-passive']);
  assert.equal(calls[0].options.headers['x-flock-passive'],'1');
});

test('local ngrok probe consumes no tunnel body',async t=>{
  const calls=mockGet(t,http,{body:'untrusted-payload'});
  assert.deepEqual(await agentApi(),{status:200,json:true});
  assert.equal(calls[0].url,'http://127.0.0.1:4040/api/tunnels');
  assert.equal(calls[0].response.destroyed,true);
  assert.equal(calls[0].response.listenerCount('data'),0);
});

test('HTTPS GET pins certificate validation, hostname, public resolver and the health path',async t=>{
  const calls=mockGet(t,https);
  const data=await publicHealth(CHECK_ORIGIN);
  assert.deepEqual(data.health,payload);
  assert.equal(calls[0].url,CHECK_ORIGIN+'/healthz');
  const options=calls[0].options;
  assert.equal(options.agent,false);
  assert.equal(options.rejectUnauthorized,true);
  assert.equal(options.minVersion,'TLSv1.2');
  assert.equal(options.family,4);
  assert.equal(typeof options.lookup,'function');
  assert.throws(()=>publicHealth('https://localhost'),{code:'URL_INVALID'});
  assert.equal(calls.length,1);
});

for (const [status,type] of [[302,'text/html'],[401,'application/json'],[200,'text/html'],[403,'application/json']]) {
  test('status '+status+' with '+type+' is never parsed as a health success',async t=>{
    const calls=mockGet(t,https,{status,type});
    const data=await publicHealth(CHECK_ORIGIN);
    assert.equal(data.health,undefined);
    assert.equal(calls.length,1);
    assert.equal(calls[0].response.destroyed,true);
  });
}

test('invalid or oversized JSON payloads fail closed',async t=>{
  mockGet(t,http,{body:'{'});
  mockGet(t,https,{body:'a'.repeat(1030)});
  await assert.rejects(localHealth(),{code:'HEALTH_UNVERIFIED'});
  await assert.rejects(publicHealth(CHECK_ORIGIN),{code:'HEALTH_UNVERIFIED'});
});

test('connection refused and TLS failure remain separate, safe error classes',async t=>{
  mockGet(t,http,{error:'ECONNREFUSED'});
  mockGet(t,https,{error:'CERT_HAS_EXPIRED'});
  assert.deepEqual(await agentApi(),{status:null,reason:'ECONNREFUSED'});
  await assert.rejects(publicHealth(CHECK_ORIGIN),{code:'NETWORK_FAILED'});
});

test('smoke cannot be green with an available API and no native config validator',async()=>{
  const reg={check:async()=>[{id:'ngrok',status:'healthy',api:{status:200,json:true}}],
    get:()=>({meta:{exe:null}})};
  const [result]=await smoke(reg,['ngrok']);
  assert.equal(result.api.result,'passed');
  assert.equal(result.configCheck.result,'blocked');
  assert.equal(result.status,'blocked');
  assert.equal(result.reason,'UNAVAILABLE');
});

test('agent smoke distinguishes an accepted handshake, missing model, skipped agent and bad reply',async()=>{
  let stopped=0;
  const stub={id:'omp',checkAcp:async()=>({handshake:true,protocolVersion:1}),checkRpc:async()=>({handshake:true}),
    start:async()=>{},stop:async()=>stopped++,sendTask:async text=>{assert.equal(text,PROBE_TEXT);return 3;},
    receiveReply:async()=>{throw new BridgeError('NO_MODEL');}};
  const reg={check:async()=>[{id:'omp',status:'available',canAcp:true},{id:'pi',status:'disabled'}],get:()=>stub};
  const [row,pi]=await smoke(reg,['omp','pi']);
  assert.equal(row.acp.result,'passed');
  assert.equal(row.prompt.result,'blocked');
  assert.equal(row.status,'blocked');
  assert.equal(pi.status,'disabled');
  assert.equal(stopped,1);
  stub.checkAcp=async()=>({handshake:false,protocolVersion:1});
  stub.checkRpc=async()=>({handshake:'false'});
  stub.receiveReply=async()=>({text:'untrusted-payload'});
  const [wrong]=await smoke(reg,['omp']);
  assert.equal(wrong.status,'failed');
  assert.equal(wrong.acp.result,'failed');
  assert.equal(wrong.rpc.result,'failed');
  assert.equal(wrong.prompt.reason,'UNEXPECTED_REPLY');
  assert.equal(JSON.stringify(wrong).includes('untrusted-payload'),false);
  assert.equal(stopped,2);
});

test('discovery preserves Unicode drive paths and filters unsafe entries', () => {
  const valid = ['C:\\用户\\工具 目录\\bin', 'D:\\开发（64）\\命令行-版本_2', 'e:\\Cafe\u0301\\pi', 'C:\\Program Files\\nodejs'];
  const invalid = ['', 'relative', '\\\\server\\share', 'C:\\bad@entry', 'C:\\bad\nline', 'C:\\bad|path', 'C:\\a:b',
    'C:\\hidden\u202eexe', 'C:\\bad\u2028line', 'K:\\invalid'];
  assert.equal(discoveryPath([...valid, ...invalid].join(';')), valid.join(';'));
  assert.equal(discoveryPath(), '');
});

test('metadata scanner does not execute unknown modules or Hermes for a version',async()=>{
  assert.deepEqual(await inspect([]),{});
  await assert.rejects(inspect(['unknown']),{code:'UNKNOWN_MODULE'});
  await assert.rejects(binaryVersion('hermes','unused'),{code:'UNKNOWN_MODULE'});
  assert.equal(await binaryVersion('pi',null),null);
  assert.equal(classifyExit('login required: /login'),'LOGIN_REQUIRED');
  assert.equal(classifyExit('unrecognized failure'),'PROCESS_FAILED');
});

test('absent process and an exception in a parser are not returned as raw error data',async t=>{
  const box=scratch();t.after(()=>box.cleanup());
  await assert.rejects(runChild({box,exe:box.work+'\\not-present.exe',args:[]}),{code:'PROCESS_FAILED'});
  await assert.rejects(runChild({box,exe:process.execPath,args:['--version'],onExit(){throw new Error('untrusted-payload');}}),{code:'IO_ERROR'});
});

test('registry discovery is limited to the enabled subset and releases resources',async()=>{
  const cfg=parseConfig(readSmall('config/flock-bridge.template.json'));
  cfg.modules.pi.enabled=false;
  const registry=await buildRegistry(cfg,['pi','hermes'],async ids=>{
    assert.deepEqual(ids,['hermes']);
    return {hermes:{command:false,service:false,markers:[],pids:[],locationsChecked:12}};
  });
  assert.deepEqual((await registry.check(['pi','hermes'])).map(r=>r.status),['disabled','not_installed']);
  await registry.stop();
});

test('overlapping start cannot race the discovery probe',async()=>{
  let finish;
  class Slow extends AgentAdapter {
    probe() {return new Promise(resolve=>{finish=resolve;});}
  }
  const agent=new Slow('pi',{enabled:true},{});
  const discovery=agent.discover();
  await assert.rejects(agent.start(),{code:'BUSY'});
  finish({status:'not_installed',reason:'NOT_INSTALLED'});
  assert.equal((await discovery).status,'not_installed');
  await agent.stop();
});

test('owned child cancellation settles even when another process holds the output pipe', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'bridge-child-'));
  t.after(() => rmSync(dir, {recursive:true, force:true}));
  const exe = process.platform === 'win32' ? process.execPath : join(dir, 'node.exe');
  if (exe !== process.execPath) symlinkSync(process.execPath, exe);
  const controller = new AbortController();
  const fixture = fileURLToPath(new URL('./fixtures/protocol-child.mjs', import.meta.url));
  let cancelledAt;
  const pending = runChild({exe, args:[fixture,'held-pipe'], box:{dir, home:dir, temp:dir},
    signal:controller.signal, timeoutMs:10000, onLine(line) {
      if (JSON.parse(line).type === 'ready') {
        cancelledAt = Date.now();
        controller.abort();
      }
    }});
  await assert.rejects(pending, {code:'CANCELLED'});
  assert.ok(Date.now() - cancelledAt < 2000);
});
