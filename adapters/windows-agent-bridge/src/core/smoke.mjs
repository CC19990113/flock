import {guard, safeError} from './errors.mjs';
import {isSemVer} from '../config/schema.mjs';
import {checkNativeConfig} from '../ngrok/config.mjs';

export const PROBE_TEXT = 'Reply exactly FLOCK_BRIDGE_OK. Do not use any tools.';
export const CHECK_ORIGIN = 'https://flock-bridge-check.ngrok-free.app'; // Syntax test only. Never contacted.

export function failure(err) {
  const {code, exitCode, diagnostic} = safeError(err).toJSON();
  return {result: ['NO_MODEL','LOGIN_REQUIRED','NOT_INSTALLED','INTERFACE_UNVERIFIED','UNAVAILABLE'].includes(code)
    ? 'blocked' : 'failed', reason: code, ...(exitCode !== undefined ? {exitCode} : {}), ...(diagnostic ? {diagnostic} : {})};
}

async function checkAgent(agent, summary) {
  const row = {...summary};
  if (agent.id === 'omp') {
    if (summary.canAcp) {
      try {
        const hello = await agent.checkAcp();
        guard(hello?.handshake === true && hello.protocolVersion === 1, 'PROTOCOL_ERROR');
        row.acp = {result: 'passed', protocolVersion: hello.protocolVersion};
      } catch (e) { row.acp = failure(e); }
    }
    try {
      const state = await agent.checkRpc();
      row.rpc = state?.handshake === true ? {result: 'passed'} : {result: 'failed', reason: 'PROTOCOL_ERROR'};
    } catch (e) { row.rpc = failure(e); }
  }
  try {
    await agent.start();
    const ticket = await agent.sendTask(PROBE_TEXT);
    const answer = await agent.receiveReply(ticket);
    row.prompt = answer.text.trim() === 'FLOCK_BRIDGE_OK'
      ? {result: 'passed'} : {result: 'failed', reason: 'UNEXPECTED_REPLY'};
  } catch (e) { row.prompt = failure(e); }
  finally { await agent.stop(); }
  const checks = [row.prompt, row.rpc, row.acp].filter(Boolean);
  const error = checks.find(c => c.result === 'failed') ?? checks.find(c => c.result === 'blocked');
  if (error) { row.status = error.result; row.reason = error.reason; }
  else row.status = 'passed';
  return row;
}

export async function smoke(registry, ids) {
  const rows = await registry.check(ids);
  const output = [];
  for (const row of rows) {
    if (row.status === 'disabled') { output.push(row); continue; }
    if (row.id === 'flock') {
      const version = isSemVer(row.health?.version) ? row.health.version : undefined;
      if (!version && (row.status === 'healthy' || row.health)) {
        output.push({id: row.id, status: 'blocked', reason: 'HEALTH_UNVERIFIED', healthProbe: {result: 'blocked'}});
      } else {
        output.push({...row, version,
          healthProbe: {result: row.status === 'healthy' ? 'passed' : 'blocked'}});
      }
    } else if (row.id === 'ngrok') {
      let configCheck;
      try {
        const v = await checkNativeConfig(registry.get(row.id).meta.exe, CHECK_ORIGIN);
        configCheck = {result: v.status, exitCode: v.exitCode};
      } catch (err) { configCheck = failure(err); }
      const api = {result: row.status === 'healthy' ? 'passed' : 'blocked',
        ...(row.reason ? {reason: row.reason} : {}), http: row.api?.status ?? null};
      const overall = {...row, configCheck, api};
      if (configCheck.result === 'failed' || (configCheck.result !== 'valid' && row.status === 'healthy')) {
        overall.status = configCheck.result === 'failed' ? 'failed' : 'blocked';
        overall.reason = configCheck.reason ?? 'CONFIG_MISMATCH';
      }
      output.push(overall);
    } else if (row.status !== 'available') {
      output.push({...row, detection: {result: row.status === 'not_installed' ? 'not_installed' : 'blocked'},
        prompt: {result: 'skipped', reason: row.reason}});
    } else {
      output.push(await checkAgent(registry.get(row.id), row));
    }
  }
  return output;
}
