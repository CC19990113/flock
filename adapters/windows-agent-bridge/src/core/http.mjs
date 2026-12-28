import http from 'node:http';
import https from 'node:https';
import {lookup} from 'node:dns';
import {BlockList, isIPv4} from 'node:net';
import {BridgeError, guard} from './errors.mjs';
import {LOOPBACK, publicOrigin} from '../config/schema.mjs';

const nonPublic = new BlockList();
for (const [net, bits] of [
  ['0.0.0.0',8], ['10.0.0.0',8], ['100.64.0.0',10], ['127.0.0.0',8], ['169.254.0.0',16],
  ['172.16.0.0',12], ['192.0.0.0',24], ['192.0.2.0',24], ['192.88.99.0',24], ['192.168.0.0',16],
  ['198.18.0.0',15], ['198.51.100.0',24], ['203.0.113.0',24], ['224.0.0.0',4], ['240.0.0.0',4],
]) nonPublic.addSubnet(net, bits);
export const publicIPv4 = address => isIPv4(address) && !nonPublic.check(address);

// Resolve once inside the TLS connection and pass only public IPv4 addresses.
// Preserve hostname for SNI and certificate validation. Never follow a redirect.
function publicLookup(host, options, callback) {
  lookup(host, {family: 4, all: true}, (err, records) => {
    if (err || !records.length || !records.every(record => publicIPv4(record.address))) {
      return callback(new BridgeError('NETWORK_FAILED'));
    }
    if (options.all) callback(null, records);
    else callback(null, records[0].address, 4);
  });
}

export function parseHealth(data) {
  let value;
  try { value = JSON.parse(data); } catch { throw new BridgeError('HEALTH_UNVERIFIED'); }
  guard(value?.ok === true && typeof value.version === 'string' && /^\d{1,4}\.\d{1,4}\.\d{1,5}$/.test(value.version)
    && Number.isSafeInteger(value.pid) && value.pid > 0 && typeof value.paused === 'boolean', 'HEALTH_UNVERIFIED');
  return {ok: true, version: value.version, pid: value.pid, paused: value.paused};
}

function boundedGet(url, {inspectHealth = false, secure = false} = {}) {
  const client = secure ? https : http;
  const timeoutMs = secure ? 8000 : 2500;
  return new Promise((resolve, reject) => {
    let timer, done = false;
    function end(result, code) {
      if (done) return;
      done = true;
      clearTimeout(timer);
      if (code) reject(new BridgeError(code));
      else resolve(result);
    }
    const req = client.get(url, {
      agent: false, maxHeaderSize: 8192,
      headers: {Accept: 'application/json', 'User-Agent': 'FlockBridgeHealth/1',
        ...(inspectHealth ? {'x-flock-passive': '1'} : {})},
      ...(secure ? {lookup: publicLookup, family: 4, rejectUnauthorized: true, minVersion: 'TLSv1.2'} : {}),
    }, res => {
      const status = res.statusCode;
      const json = /^application\/json(?:;|$)/i.test(res.headers['content-type'] ?? '');
      if (!inspectHealth || status !== 200 || !json) {
        // Never consume a tunnel listing, error page, redirect or unexpected body.
        end({status, json});
        res.destroy();
        return;
      }
      let data = '';
      res.setEncoding('utf8');
      res.on('data', chunk => {
        if (data.length + chunk.length > 1024) {
          end(null, 'HEALTH_UNVERIFIED');
          res.destroy();
        } else data += chunk;
      });
      res.on('end', () => {
        try { end({status, json, health: parseHealth(data)}); }
        catch { end(null, 'HEALTH_UNVERIFIED'); }
      });
      res.on('error', () => end(null, 'NETWORK_FAILED'));
    });
    timer = setTimeout(() => { end(null, 'NETWORK_FAILED'); req.destroy(); }, timeoutMs);
    req.on('error', err => {
      if (err.code === 'ECONNREFUSED' && !secure) end({status: null, reason: 'ECONNREFUSED'});
      else end(null, 'NETWORK_FAILED');
    });
  });
}

export const localHealth = () => boundedGet(LOOPBACK + '/healthz', {inspectHealth: true});
export const agentApi = () => boundedGet('http://127.0.0.1:4040/api/tunnels');
export const publicHealth = origin => boundedGet(publicOrigin(origin) + '/healthz', {inspectHealth: true, secure: true});
