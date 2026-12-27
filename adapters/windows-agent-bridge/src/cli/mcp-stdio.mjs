import {createMcpSession} from '../core/mcp.mjs';
import {guard} from '../core/errors.mjs';
import {once} from 'node:events';

async function serve() {
  const args = process.argv.slice(2);
  guard(!args.length || (args.length === 2 && args[0] === '--allow-task'), 'INVALID_ARGUMENT');
  const session = createMcpSession({agent: args[1]});
  let buffer = '';
  process.stdin.setEncoding('utf8');
  // Serialize calls and apply stream backpressure. No socket, log or prompt transcript.
  for await (const chunk of process.stdin) {
    buffer += chunk;
    let boundary;
    while ((boundary = buffer.indexOf('\n')) >= 0) {
      guard(boundary < 16384, 'OUTPUT_LIMIT');
      const line = buffer.slice(0, boundary).trim();
      buffer = buffer.slice(boundary + 1);
      if (!line) continue;
      let response, request;
      try { request = JSON.parse(line); }
      catch { response = {jsonrpc: '2.0', id: null, error: {code: -32700, message: 'Parse error'}}; }
      response ??= await session(request);
      if (response && !process.stdout.write(JSON.stringify(response) + '\n')) await once(process.stdout, 'drain');
    }
    guard(buffer.length < 16384, 'OUTPUT_LIMIT');
  }
}
try { await serve(); } catch { process.exitCode = 1; }
