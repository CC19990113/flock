import {loadConfig} from '../config/index.mjs';
import {exactKeys, MODULES} from '../config/schema.mjs';
import {requireTask} from './adapter.mjs';
import {buildRegistry} from './app.mjs';
import {guard, safeError} from './errors.mjs';
import {checkpointRow} from '../state/index.mjs';

const protocolVersion = '2024-11-05'; // pinned by Flock 0.3.6 mcp_hub.rs
const healthTool = {name: 'flock_bridge_health', description: 'Read sanitized local bridge module health.',
  inputSchema: {type: 'object', properties: {}, additionalProperties: false}};
const taskTool = agent => ({
  name: 'flock_bridge_' + agent, description: 'Submit one non-sensitive text request to isolated ' + agent + '. No tools or session reuse.',
  inputSchema: {type: 'object', properties: {text: {type: 'string', minLength: 1, maxLength: 4096}},
    required: ['text'], additionalProperties: false},
});
function result(id, value) { return {jsonrpc: '2.0', id, result: value}; }
function fault(id, code, message) { return {jsonrpc: '2.0', id, error: {code, message}}; }
function content(text, isError = false) { return {content: [{type: 'text', text}], isError}; }

export function createMcpSession({agent, config = loadConfig, makeRegistry = buildRegistry} = {}) {
  guard(agent === undefined || agent === 'omp' || agent === 'pi', 'INVALID_ARGUMENT');
  let lifecycle = 'new';
  async function call(cfg, params) {
    const args = params?.arguments ?? {};
    const health = params?.name === healthTool.name;
    guard(cfg.modules.flock.enabled, 'DISABLED');
    if (health) guard(exactKeys(args, []), 'INVALID_ARGUMENT');
    else {
      guard(agent && params?.name === taskTool(agent).name && cfg.modules[agent].enabled, 'DISABLED');
      guard(exactKeys(args, ['text']), 'INVALID_ARGUMENT');
      requireTask(args.text);
    }
    const registry = await makeRegistry(cfg, health ? MODULES : [agent]);
    try {
      if (health) return content(JSON.stringify((await registry.check()).map(checkpointRow)));
      const adapter = registry.get(agent);
      await adapter.start();
      const reply = await adapter.receiveReply(await adapter.sendTask(args.text));
      requireTask(reply.text); // Reject unsuitable output instead of forwarding it.
      return content(reply.text);
    } finally { await registry.stop(); }
  }
  return async function message(msg) {
    if (!msg || msg.jsonrpc !== '2.0' || typeof msg.method !== 'string') return fault(null, -32600, 'Invalid request');
    if (!Object.hasOwn(msg, 'id')) {
      if (msg.method === 'notifications/initialized' && lifecycle === 'starting') lifecycle = 'ready';
      return null;
    }
    const {id, method, params} = msg;
    if (!Number.isSafeInteger(id) && !(typeof id === 'string' && /^[a-zA-Z0-9_-]{1,24}$/.test(id))) {
      return fault(null, -32600, 'Invalid request id');
    }
    if (method === 'ping') return result(id, {});
    if (method === 'initialize' && lifecycle === 'new') {
      lifecycle = 'starting';
      return result(id, {protocolVersion, capabilities: {tools: {}}, serverInfo: {name: 'flock-bridge-local', version: '1.0.0'}});
    }
    if (lifecycle !== 'ready') return fault(id, -32002, 'Initialize first');
    try {
      const cfg = config();
      if (method === 'tools/list') {
        const tools = [];
        if (cfg.modules.flock.enabled) {
          tools.push(healthTool);
          if (agent && cfg.modules[agent].enabled) tools.push(taskTool(agent));
        }
        return result(id, {tools});
      }
      if (method === 'tools/call') return result(id, await call(cfg, params));
      return fault(id, -32601, 'Method not found');
    } catch (e) {
      const {code, message} = safeError(e).toJSON();
      return method === 'tools/call' ? result(id, content(code + ' | ' + message, true)) : fault(id, -32603, code);
    }
  };
}
