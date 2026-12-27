import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import {ADAPTER_PATH, ROOT, readSmall} from '../src/core/workspace.mjs';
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

test('all requested guides exist, have closed fences and link to workspace files',()=>{
  for (const file of documents) {
    const body=read(file);
    assert.ok(body.length>900,file);
    assert.equal((body.match(/^```/gm)??[]).length%2,0,file);
    for (const [,url] of body.matchAll(/\]\(([^)\s]+)\)/g)) {
      if (url.startsWith('https://')||url.startsWith('#')) continue;
      const target=path.resolve(ROOT,path.dirname(file),url.split('#')[0]);
      assert.ok(target.startsWith(ROOT + path.sep) && !target.includes('.monitor'),file);
      assert.ok(fs.statSync(target).isFile(),file);
    }
  }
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
