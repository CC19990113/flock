import {MODULES} from '../config/schema.mjs';
import {guard} from '../core/errors.mjs';
import {atomicWrite, pretty} from '../core/workspace.mjs';

const states = new Set(['disabled','healthy','paused','blocked','available','degraded',
  'not_installed','stopped','ready','passed','failed','unknown']);
const outcomes = new Set(['passed','failed','blocked','skipped','valid','not_installed','disabled']);
const reasons = new Set(['UNAVAILABLE','NOT_INSTALLED','INTERFACE_UNVERIFIED','NO_MODEL','LOGIN_REQUIRED',
  'PROCESS_FAILED','PROCESS_TIMEOUT','PROTOCOL_ERROR','NETWORK_FAILED','ECONNREFUSED','UNSAFE_BIND',
  'HEALTH_UNVERIFIED','PORT_CONFLICT','API_UNVERIFIED','OUTPUT_LIMIT','CANCELLED','CONFIG_MISMATCH',
  'IO_ERROR','DISABLED','UNEXPECTED_REPLY','INVALID_ARGUMENT']);

// Persist only named enums and scalar observations. No child output, prompt,
// session identifier, config content, peer list or arbitrary diagnostic text.
export function checkpointRow(row) {
  guard(MODULES.includes(row.id) && states.has(row.status), 'INVALID_ARGUMENT');
  const safe = {id: row.id, status: row.status};
  if (typeof row.version === 'string' && /^\d{1,4}\.\d{1,4}\.\d{1,5}(?:-msix-stable|-stable)?$/.test(row.version)) safe.version = row.version;
  if (reasons.has(row.reason)) safe.reason = row.reason;
  if (Number.isInteger(row.http)) safe.http = row.http;
  if (typeof row.loopbackOnly === 'boolean') safe.loopbackOnly = row.loopbackOnly;
  if (Array.isArray(row.pids)) safe.processCount = row.pids.length;
  for (const name of ['prompt','rpc','acp','detection','api','configCheck','healthProbe']) {
    const check = row[name];
    if (!check || !outcomes.has(check.result)) continue;
    safe[name] = {result: check.result};
    if (name === 'acp' && check.protocolVersion === 1) safe[name].protocolVersion = 1;
    if (reasons.has(check.reason)) safe[name].reason = check.reason;
    if (Number.isInteger(check.exitCode)) safe[name].exitCode = check.exitCode;
    if (check.diagnostic === 'No default model') safe[name].diagnostic = 'No default model';
  }
  return safe;
}

export function runtimeSnapshot(operation, rows) {
  guard(['doctor', 'smoke', 'health'].includes(operation), 'INVALID_ARGUMENT');
  return {schemaVersion: 1, updatedAt: new Date().toISOString(), operation, modules: rows.map(checkpointRow)};
}
export function saveRuntime(operation, rows) {
  const state = runtimeSnapshot(operation, rows);
  atomicWrite('state/runtime.json', pretty(state));
  return state;
}
