import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import {ADAPTER_PATH, ROOT, readSmall, scratch} from '../src/core/workspace.mjs';
import {collectTests, ompSummary, verificationExit, verifyMcpFrames} from '../scripts/verify.mjs';
import {LOOPBACK, MODULES, publicOrigin, SECURITY, validateConfig} from '../src/config/schema.mjs';
import {projectFiles} from '../src/state/development.mjs';

const documents = ['README.md','docs/inventory.md','docs/architecture.md','docs/ngrok-guide.md',
  'docs/verification-report.md','docs/known-limitations-and-rollback.md'];
const ownedContent = ['config/flock-bridge.template.json','config/flock-bridge.schema.json',
  'config/flock-mcp.template.json',...documents];
const read = file => file === 'README.md' ? fs.readFileSync(path.join(ROOT,file),'utf8') : readSmall(file,131072);

test('development manifest lists the deliverables once and excludes mutable plans and profiles',()=>{
  const files=projectFiles();
  assert.equal(files.length,new Set(files).size);
  assert.ok(ownedContent.every(f=>files.includes(f)));
  assert.ok(!files.includes('state/runtime.json'));
  const checkpoint = JSON.parse(read('state/dev-checkpoint.json'));
  assert.equal(checkpoint.workspace,ADAPTER_PATH);
  assert.equal(checkpoint.fileCount,files.length);
  assert.deepEqual(checkpoint.files,files);
  assert.ok(files.every(f=>!/(?:scratch\/|plans\/|\.local\.json$|\.monitor\/)/.test(f)));
});

test('machine-readable schema agrees with strict runtime settings and example',()=>{
  const schema=JSON.parse(read('config/flock-bridge.schema.json'));
  const template=validateConfig(JSON.parse(read('config/flock-bridge.template.json')));
  function check(entry, sample) {
    if (entry.type === 'object') {
      assert.equal(entry.additionalProperties,false);
      assert.deepEqual(entry.required,Object.keys(sample));
      assert.deepEqual(entry.required,Object.keys(entry.properties));
      for (const [key,prop] of Object.entries(entry.properties)) check(prop,sample[key]);
    }
    if (Object.hasOwn(entry,'const')) assert.equal(entry.const,sample);
    if (entry.type==='integer') assert.ok(Number.isSafeInteger(sample) && sample>=entry.minimum && sample<=entry.maximum);
    if (entry.type==='boolean') assert.equal(typeof sample,'boolean');
    if (entry.enum) assert.ok(entry.enum.includes(sample));
  }
  check(schema,template);
  assert.deepEqual(schema.properties.modules.required,MODULES);
  for(const [key,value] of Object.entries(SECURITY)) assert.equal(schema.properties.security.properties[key].const,value);
  const modules=schema.properties.modules.properties;
  assert.equal(modules.flock.properties.url.const,LOOPBACK);
  const reg=new RegExp(modules.ngrok.properties.url.pattern);
  for (const url of ['https://fixture.ngrok-free.app','https://one.ngrok.dev','https://one.ngrok.app/path','http://127.0.0.1','https://ab.ngrok-free.dev:443']) {
    let ok;
    try { publicOrigin(url); ok=true; } catch {ok=false;}
    assert.equal(reg.test(url),ok);
  }
});

function checkLink(source, url) {
  const [file, anchor] = url.split('#');
  const target = file ? path.resolve(path.dirname(source), file) : source;
  assert.ok(target.startsWith(ROOT + path.sep) && !target.includes('.monitor'), url);
  assert.ok(fs.statSync(target).isFile(), url);
  if (anchor !== undefined) {
    assert.ok(target.endsWith('.md') && anchor, url);
    const body = fs.readFileSync(target, 'utf8').replace(/^```[^]*?^```[ \t]*\r?$/gm, '');
    const slugs = [...body.matchAll(/^#{1,6} +(.+)$/gm)].map(([, heading]) =>
      heading.trim().toLowerCase().replace(/[^\p{L}\p{N}_ -]/gu, '').replaceAll(' ', '-'));
    assert.ok(slugs.includes(decodeURIComponent(anchor)), url);
  }
  return target;
}

test('all requested guides exist, have closed fences and link to workspace files and headings',()=>{
  for (const file of documents) {
    const body=read(file);
    assert.ok(body.length>900,file);
    assert.equal((body.match(/^```/gm)??[]).length%2,0,file);
    for (const [,url] of body.matchAll(/\]\(([^)\s]+)\)/g)) {
      if (!url.startsWith('https://')) checkLink(path.join(ROOT, file), url);
    }
  }
});

test('both root READMEs and Cloud Bridge link to the adapter and ngrok guide', () => {
  for (const file of ['README.md', 'README.zh-CN.md', 'docs/cloud-bridge.md']) {
    const source = path.resolve(ROOT, '../..', file);
    const body = fs.readFileSync(source, 'utf8');
    const urls = [...body.matchAll(/\]\(([^)\s]+)\)/g)].map(m => m[1]).filter(url => url.includes(ADAPTER_PATH + '/'));
    const targets = urls.map(url => checkLink(source, url));
    for (const required of ['README.md', 'docs/ngrok-guide.md']) {
      assert.ok(targets.includes(path.join(ROOT, required)), file + ' -> ' + required);
    }
  }
  assert.throws(() => checkLink(path.join(ROOT, 'README.md'), '#missing-heading'), assert.AssertionError);
  assert.throws(() => checkLink(path.join(ROOT, 'docs/verification-report.md'), '#tests-86'), assert.AssertionError);
});

test('verifier collects every top-level test file, including digits, dots and Unicode', t => {
  const box = scratch(); t.after(() => box.cleanup());
  const files = ['2.test.mjs', 'new_API.1.test.mjs', '测试.test.mjs'];
  for (const file of [...files, 'other.mjs', 'x.test.mjs.bak']) fs.writeFileSync(path.join(box.work, file), '');
  fs.mkdirSync(path.join(box.work, 'directory.test.mjs'));
  assert.deepEqual(collectTests(box.work), files.map(file => 'tests/' + file));
});

test('verifier correlates MCP IDs and requires each module exactly once', () => {
  const requests = [{id:7,method:'initialize'}, {method:'notifications/initialized'},
    {id:9,method:'tools/list'}, {id:'health',method:'tools/call'}];
  const init = {jsonrpc:'2.0', id:7, result:{protocolVersion:'2024-11-05'}};
  const list = {jsonrpc:'2.0', id:9, result:{tools:[{name:'flock_bridge_health'}]}};
  const rows = MODULES.map(id => ({id, status:'healthy'})).reverse();
  const call = data => ({jsonrpc:'2.0', id:'health', result:{isError:false, content:[{type:'text', text:JSON.stringify(data)}]}});
  const health = call(rows);
  const malformed = call(rows);
  malformed.result.content[0].text = '{';
  assert.deepEqual(verifyMcpFrames(requests, [health, init, list]), rows);
  for (const frames of [[init, list], [init, list, malformed], [init, list, health, health], [init, list, {...health, id:9}],
    [init, list, {...health, id:'other'}], [init, {...list, id:'9'}, health],
    [{...init, id:9}, {...list, id:7}, health], [init, list, {...health, error:{}}],
    [init, list, call(rows.slice(1))], [init, list, call([...rows.slice(1), rows[1]])],
    [init, list, call([...rows.slice(1), {id:'unknown', status:'healthy'}])]]) {
    assert.throws(() => verifyMcpFrames(requests, frames), {code:'PROTOCOL_ERROR'});
  }
});

test('verification includes doctor failures and describes only observed OMP checks', () => {
  const commands = ['doctor', 'health', 'smoke'].map(command => ({command, exitCode:0}));
  assert.equal(verificationExit(commands), 0);
  for (const entry of commands) {
    entry.exitCode = 2;
    assert.equal(verificationExit(commands), 2);
    entry.exitCode = 0;
  }
  assert.match(ompSummary([]), /absent/);
  const omp = {id:'omp',status:'not_installed',reason:'NOT_INSTALLED',prompt:{result:'skipped'}};
  assert.match(ompSummary([omp]), /not_installed.*ACP not run, RPC not run, prompt skipped/);
  assert.match(ompSummary([{id:'omp',status:'blocked',rpc:{result:'passed'},prompt:{result:'blocked',reason:'NO_MODEL'}}]),
    /ACP not run, RPC passed, prompt blocked \(NO_MODEL\)/);
});

test('public templates and guides contain no personal addresses or embedded authentication values',()=>{
  const patterns=[
    /\b[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}\b/i,
    /\b(?:authtoken|api[_-]?key|password|cookie|access[_-]?token)["']?\s*[:=]\s*["']?[A-Za-z0-9_.-]{5,}/i,
    /\bbearer\s+[a-z0-9_-]{18,}/i,
    /https?:\/\/[^/\s]+@/i,
  ];
  for (const file of ownedContent) {
    const body=read(file);
    assert.ok(patterns.every(reg=>!reg.test(body)),file);
  }
});

test('Windows entry points and optional server resolve only inside the intended project',()=>{
  const cmd=read('scripts/flock-bridge.cmd');
  const ps=read('scripts/flock-bridge.ps1');
  for(const src of [cmd,ps]){
    assert.ok(src.includes('src\\cli\\index.mjs'));
    assert.ok(src.includes('ngrok-wizard --interactive --write'));
    assert.ok(!/ExecutionPolicy|Start-Process|Invoke-Expression/i.test(src));
  }
  const registration=JSON.parse(read('config/flock-mcp.template.json'));
  assert.equal(registration.transport.command,'node');
  assert.equal(registration.transport.cwd,'<ADAPTER_ROOT>');
  assert.deepEqual(registration.transport.args,['<ADAPTER_ROOT>\\src\\cli\\mcp-stdio.mjs']);
  assert.equal(registration.transport.args[0].replace('<ADAPTER_ROOT>',()=>ROOT),path.join(ROOT,'src','cli','mcp-stdio.mjs'));
});
