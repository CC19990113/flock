import fs from 'node:fs';
import path from 'node:path';
import {publicOrigin, LOOPBACK} from '../config/schema.mjs';
import {runChild} from '../core/child.mjs';
import {atomicWrite, ensureDir, local, scratch} from '../core/workspace.mjs';
import {guard} from '../core/errors.mjs';

export const BLOCK_OTHER_ROUTES = "!((req.method == 'GET' && req.url.path in ['/healthz', '/api/v1/federation/inbox']) || (req.method == 'POST' && req.url.path in ['/api/v1/federation/inbox/ack', '/api/v1/federation/reply']))";

export function renderEndpoint(origin) {
  const url = publicOrigin(origin);
  return [
    'version: 3',
    'agent:',
    '  web_addr: 127.0.0.1:4040',
    '  inspect_db_size: -1',
    '  log: "false"',
    'endpoints:',
    '  - name: flock-cloud-pull',
    '    url: ' + url,
    '    upstream:',
    '      url: ' + LOOPBACK,
    '    traffic_policy:',
    '      on_http_request:',
    '        - expressions:',
    '            - ' + JSON.stringify(BLOCK_OTHER_ROUTES),
    '          actions:',
    '            - type: custom-response',
    '              config:',
    '                status_code: 404',
    '                body: "Not found"',
    '',
  ].join('\n');
}

export function validateEndpoint(text, origin) {
  // Accept only our canonical output (LF or CRLF). A permissive YAML parser
  // could let a second endpoint, alias, override or duplicate key slip through.
  guard(typeof text === 'string' && text.replaceAll('\r\n', '\n') === renderEndpoint(origin), 'CONFIG_MISMATCH');
  return true;
}

export function writeEndpoint(origin) {
  const content = renderEndpoint(origin);
  validateEndpoint(content, origin);
  ensureDir('state/plans');
  const relative = 'state/plans/ngrok-endpoint.yml';
  atomicWrite(relative, content, {exclusive: true});
  return local(relative);
}

export async function checkNativeConfig(exe, origin) {
  guard(exe, 'UNAVAILABLE');
  const content = renderEndpoint(origin);
  validateEndpoint(content, origin);
  const box = scratch();
  try {
    const file = path.join(box.dir, 'endpoint.yml');
    fs.writeFileSync(file, content, {flag: 'wx', mode: 0o600});
    return await runChild({exe, box, args: ['config','check','--config',file],
      onExit: text => {
        guard(/\bvalid configuration file/i.test(text), 'CONFIG_MISMATCH');
        return {status: 'valid', exitCode: 0, check: 'ngrok config check --config', isolated: true};
      }});
  } finally { box.cleanup(); }
}
