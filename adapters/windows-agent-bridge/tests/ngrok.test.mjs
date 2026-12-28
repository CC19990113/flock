import test from 'node:test';
import assert from 'node:assert/strict';
import {isSemVer, LOOPBACK, publicOrigin, SECURITY} from '../src/config/schema.mjs';
import {parseBinaryVersion} from '../src/core/discovery.mjs';
import {smoke} from '../src/core/smoke.mjs';
import {checkpointRow} from '../src/state/index.mjs';
import {FlockBridge, federationPlan, onlyFlockLoopback} from '../src/core/flock.mjs';
import {parseHealth, publicIPv4} from '../src/core/http.mjs';
import {BLOCK_OTHER_ROUTES, renderEndpoint, validateEndpoint} from '../src/ngrok/config.mjs';
import {NgrokModule, verifyHttps} from '../src/ngrok/health.mjs';
import {servicePlan} from '../src/ngrok/service.mjs';
import {cloudBundle} from '../src/ngrok/bundle.mjs';
import {wizard, wizardSteps} from '../src/ngrok/wizard.mjs';

const origin = 'https://flock-bridge-check.ngrok-free.app';
const meta = {exe: 'fixture', pids: [71], listeners: [{address:'127.0.0.1',pid:71}]};
const health = {ok:true, version:'0.3.6',pid:71,paused:false};
const config = {enabled:true, url:LOOPBACK};
const version = async () => '0.3.6';
const good = async () => ({status:200,health});
const flock = () => new FlockBridge(config,meta,good,version);
const code = expected => err => err.code === expected;

test('only an exact, exclusive, owned IPv4 loopback listener is accepted', async () => {
  assert.ok(onlyFlockLoopback(meta));
  for (const listeners of [[], [{address:'other',pid:71}], [{address:'127.0.0.1',pid:72}],
    [...meta.listeners, {address:'other',pid:71}], [{address:'::1',pid:71}]]) {
    const bridge = new FlockBridge(config, {...meta,listeners}, () => assert.fail('unsafe request'), version);
    const status = await bridge.healthCheck();
    assert.equal(status.status,'blocked');
    assert.equal(status.reason, listeners.length ? 'UNSAFE_BIND' : 'UNAVAILABLE');
  }
  assert.throws(() => new FlockBridge({...config,url:'http://0.0.0.0:47200'},meta), code('CONFIG_INVALID'));
});

test('Flock confirms identity and distinguishes refused, unverified and paused states', async () => {
  const live = await flock().healthCheck();
  assert.equal(live.status,'healthy');
  assert.equal(live.loopbackOnly,true);
  for (const [response,expected] of [
    [{status:401},'blocked'], [{status:200,health:{...health,pid:84}},'blocked'],
    [{status:200,health:{...health,paused:true}},'paused'], [{status:null},'blocked'],
  ]) {
    const bridge = new FlockBridge(config,meta,async()=>response,version);
    assert.equal((await bridge.discover()).status,expected);
  }
});

test('health payload must have expected types and only allowed fields survive', () => {
  assert.deepEqual(parseHealth(JSON.stringify({...health, extra:'discard'})),health);
  for (const body of ['{}','false','<html>',JSON.stringify({...health,version:'other'}),
    JSON.stringify({...health,ok:1}),JSON.stringify({...health,paused:'false'}),JSON.stringify({...health,pid:-1})]) {
    assert.throws(()=>parseHealth(body),code('HEALTH_UNVERIFIED'));
  }
});

test('CLI, health, smoke and checkpoints preserve the same bounded SemVer', async () => {
  for (const value of ['0.3.6', '0.4.0-beta.3', '0.4.0-beta.5', '0.4.0-rc.1', '0.4.0-stable',
    '0.4.0-msix-stable', '0.4.0+build.1', '0.4.0-rc.1+build.007', '1.2.3-' + 'a'.repeat(58)]) {
    assert.equal(isSemVer(value), true);
    for (const prefix of ['', 'v', 'flock ', 'omp/', 'ngrok version ', 'pi v', 'pi/']) {
      assert.equal(parseBinaryVersion(prefix + value + '\r\n'), value);
    }
    const parsed = parseHealth(JSON.stringify({...health, version:value}));
    const bridge = new FlockBridge(config, meta, async () => ({status:200, health:parsed}), async () => value);
    const row = await bridge.healthCheck();
    assert.equal(row.cliVersion, value);
    assert.equal(row.health.version, value);
    const expected = {id:'flock', status:'healthy', version:value, http:200, loopbackOnly:true, processCount:1};
    assert.deepEqual(checkpointRow(row), expected);
    const [result] = await smoke({check:async () => [row]}, ['flock']);
    assert.deepEqual(checkpointRow(result), {...expected, healthProbe:{result:'passed'}});
  }
});

test('invalid SemVer cannot pass discovery, health, smoke or persistence', async () => {
  for (const value of [null, 3, '', '1.2', '1.2.3.4', '01.2.3', '0.4.0-01', '0.4.0-', '0.4.0+',
    '0.4.0-beta..3', '0.4.0+build..1', '0.4.0-x_y', '0.4.0+a+b', ' 0.4.0', '0.4.0 ', '0.4.0-b eta',
    '0.4.0\n', '0.4.0\r', '0.4.0-\x00', '0.4.0+编译', '1.2.3-' + 'a'.repeat(59)]) {
    assert.equal(isSemVer(value), false);
    assert.throws(() => parseBinaryVersion('flock ' + value + '\r\n'), code('PROTOCOL_ERROR'));
    const bad = {...health, version:value};
    assert.throws(() => parseHealth(JSON.stringify(bad)), code('HEALTH_UNVERIFIED'));
    const bridge = new FlockBridge(config, meta, async () => ({status:200, health:bad}), version);
    assert.equal((await bridge.healthCheck()).reason, 'HEALTH_UNVERIFIED');
    const row = {id:'flock', status:'healthy', health:bad, version:value};
    const [result] = await smoke({check:async () => [row]}, ['flock']);
    assert.equal(result.status, 'blocked');
    assert.equal(result.healthProbe.result, 'blocked');
    assert.deepEqual(checkpointRow(row), {id:'flock', status:'healthy'});
  }
  const invalidCli = new FlockBridge(config, meta, good, async () => 'invalid');
  assert.equal((await invalidCli.healthCheck()).reason, 'PROTOCOL_ERROR');
  const noCli = new FlockBridge(config, meta, good, async () => null);
  assert.equal((await noCli.healthCheck()).status, 'healthy');
});

test('public URL guard accepts assigned domains but rejects extra authority, ports and paths', () => {
  for (const suffix of ['ngrok.app','ngrok-free.app','ngrok.dev','ngrok-free.dev']) {
    const url='https://a-b.' + suffix;
    assert.equal(publicOrigin(url),url);
  }
  for (const url of [null,'','http://flock.ngrok-free.app','https://127.0.0.1','https://example.com',
    origin + ':443',origin + '/path',origin + '/',origin + '?x',origin + '#x',origin + '.example.net',
    origin + '\n', 'https://@flock.ngrok.app', 'https://-name.ngrok.dev','https://xn--name.ngrok.app',
    'https://nested.example.ngrok.app', 'https://*.ngrok.app', 'https://a.ngrok.app\nextra: 2',
    'https://'+ 'a'.repeat(64) +'.ngrok.app']) {
    assert.throws(()=>publicOrigin(url),code('URL_INVALID'));
  }
});

test('private, reserved, non-IP and link-local addresses are rejected before TLS', () => {
  for (const ip of ['127.0.0.1','10.3.2.1','192.168.0.1','172.20.1.1','100.64.0.5','169.254.169.254',
    '198.18.1.1','224.1.1.1','255.255.255.255','192.0.2.1','::1','invalid']) assert.equal(publicIPv4(ip),false);
  assert.equal(publicIPv4('1.1.1.1'),true);
});

test('HTTPS verification requires matching health identity and refuses errors, redirect or a paused daemon', async () => {
  let count = 0;
  const check = await verifyHttps(origin,flock(),async url => { count++; assert.equal(url,origin); return good(); });
  assert.equal(check.status,'verified');
  for (const response of [{status:200},{status:302,health},{status:403},
    {status:200,health:{...health,pid:999}}, {status:200,health:{...health,version:'1.2.3'}},
    {status:200,health:{...health,paused:true}}]) {
    const data=await verifyHttps(origin,flock(),async () => response);
    assert.equal(data.status,'blocked');
  }
  const paused = new FlockBridge(config,meta,async()=>({status:200,health:{...health,paused:true}}),version);
  await assert.rejects(verifyHttps(origin,paused,async()=>{count++;return good();}),code('HEALTH_UNVERIFIED'));
  assert.equal(count,1);
});

test('v3 template contains only the exact CloudPull methods and never rewrites Host', () => {
  const text=renderEndpoint(origin);
  assert.ok(text.startsWith('version: 3\n'));
  assert.ok(text.includes('web_addr: 127.0.0.1:4040'));
  assert.ok(text.includes('inspect_db_size: -1'));
  assert.ok(text.includes('url: '+LOOPBACK));
  assert.equal((text.match(/- name:/g)??[]).length,1);
  assert.ok(text.includes('status_code: 404'));
  assert.equal(/authtoken|password|cookie|host_header|add-headers|0\.0\.0\.0|\/dispatch|\/mcp|\/peers/i.test(text),false);
  assert.deepEqual(BLOCK_OTHER_ROUTES.match(/\/[\w/]+/g),['/healthz','/api/v1/federation/inbox','/api/v1/federation/inbox/ack','/api/v1/federation/reply']);
  assert.equal(validateEndpoint(text.replaceAll('\n','\r\n'),origin),true);
});

test('endpoint validation rejects alternate upstream, privilege expansion, extra keys and URL substitution', () => {
  const text=renderEndpoint(origin);
  for (const bad of [text.replace('47200','47201'),text.replace('127.0.0.1','0.0.0.0'),
    text.replace('reply','dispatch'),text+'extra: true\n',text.replace(origin, 'https://other.ngrok.dev'),
    text.replace('inspect_db_size: -1','inspect_db_size: 100'),text.replace('POST','PUT')]) {
    assert.throws(()=>validateEndpoint(bad,origin),code('CONFIG_MISMATCH'));
  }
});

test('local API owner must match ngrok, and service alone does not prove a tunnel', async () => {
  const readApi = async () => ({status:200,json:true});
  const verified = await new NgrokModule(config,meta,readApi,version).healthCheck();
  assert.equal(verified.status,'healthy');
  const other = new NgrokModule(config,{...meta,pids:[12]},()=>assert.fail('wrong owner'),version);
  assert.equal((await other.discover()).reason,'PORT_CONFLICT');
  const service = {state:'Running',pid:71};
  const mod = new NgrokModule(config,{...meta,service,listeners:[]},async()=>({status:null,reason:'ECONNREFUSED'}),version);
  assert.equal((await mod.discover()).status,'degraded');
  assert.equal(mod.getStatus().reason,'ECONNREFUSED');
});

for (const [condition,decision] of [
  [{service:{state:'Running'},pids:[1]},'preserve_running_service'],
  [{service:{state:'Stopped'}},'review_existing_service'],
  [{pids:[12]},'preserve_existing_process'],
  [{msix:true},'review_msix'],
  [{listeners:[{address:'other'}]},'resolve_port_conflict'],
  [{cli:false},'review_binary'],
  [{cli:true,version:'3.0.1'},'standalone_review'],
]) test('service plan stays inert for ' + decision, () => {
  const plan=servicePlan(condition);
  assert.ok(plan.dryRun);
  assert.equal(plan.decision,decision);
  assert.equal(Boolean(plan.reviewOnly),decision==='standalone_review');
  if (plan.reviewOnly) {
    assert.match(plan.reviewOnly[0],/service install --config/);
    assert.match(plan.reviewOnly[1],/service start/);
  }
});

test('CloudPull plans limit both the identity and the room access path', () => {
  const plan=cloudBundle(origin);
  assert.deepEqual(plan.grant.scopes,['cloud:inbox','cloud:reply']);
  assert.equal(plan.peer.endpoint.kind,'cloud_pull');
  assert.equal(plan.grant.node_id,plan.peer.id);
  assert.equal(plan.deployable,false);
  assert.equal(plan.peer.permissions.skip_permissions,false);
  assert.equal(plan.peer.permissions.allowed_callers.length,1);
  assert.equal(plan.peer.permissions.allow_new_session,false);
  assert.equal(plan.peer.permissions.max_autonomous_hops,2);
  assert.equal(plan.peer.permissions.can_initiate,true);
  assert.ok(!plan.grant.scopes.includes('federation:dispatch'));
  assert.equal(plan.peer.permissions.elicitation_policy,'deny_all');
  assert.deepEqual(plan.security,SECURITY);
  const {reviewCommand,dryRun}=federationPlan(origin);
  assert.equal(dryRun,true);
  for (const arg of ['--listen loopback','--allow-remote-verify-cmd false','--workspace-projection false',
    '--allow-any-tunnel-host false','--allow-unbound-node-identity false','--url '+LOOPBACK]) assert.ok(reviewCommand.includes(arg));
  assert.equal(reviewCommand.includes('enable'),false);
});

test('wizard describes login, URL, private storage, endpoint, service, verification and onboarding', async () => {
  const ngrok = {healthCheck:async()=>({status:'degraded',cli:false,service:{state:'Running'},pids:[4]})};
  const plan=await wizard({ngrok,flock:flock(),origin});
  assert.equal(plan.dryRun,true);
  assert.equal(plan.changesSystem,false);
  assert.equal(plan.https,'not_checked');
  assert.ok(!plan.endpointFile);
  assert.deepEqual(plan.steps.map(s=>s.id),['account','domain','storage','endpoint','service','https','bundle','problems']);
  assert.equal(plan.service.decision,'preserve_running_service');
  assert.match(wizardSteps(origin,plan.service)[2].action,/Never paste/);
  const paused=await wizard({ngrok,flock:flock(),origin,confirm:async s=>s.id!=='storage'});
  assert.equal(paused.pausedAt,'storage');
  assert.equal(paused.endpointFile,undefined);
  const missing=await wizard({ngrok,flock:flock()});
  assert.equal(missing.pausedAt,'domain');
  await assert.rejects(wizard({ngrok,flock:flock(),origin,write:true}),code('CONFIG_MISMATCH'));
});

test('interactive wizard selects a public origin, handles a blank URL and stops at the private storage gate', async () => {
  const ngrok={healthCheck:async()=>({status:'degraded',cli:false,pids:[]})};
  const called=[];
  const confirm=async step=>{called.push(step.id);return step.id!=='storage';};
  const stop=await wizard({ngrok,flock:flock(),write:true,confirm,selectOrigin:async()=>origin});
  assert.deepEqual(called,['account','storage']);
  assert.equal(stop.pausedAt,'storage');
  assert.ok(stop.endpoint.includes(origin));
  assert.equal(stop.endpointFile,undefined);
  const blank=await wizard({ngrok,flock:flock(),write:true,confirm,selectOrigin:async()=>''});
  assert.equal(blank.pausedAt,'domain');
  await assert.rejects(wizard({ngrok,flock:flock(),confirm,selectOrigin:async()=>'http://127.0.0.1'}),code('URL_INVALID'));
});
