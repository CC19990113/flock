// Synthetic transport fixture for automated tests only. No live tool invokes this.
import {createInterface} from 'node:readline';
const mode = process.argv[2];
const send = msg => process.stdout.write(JSON.stringify(msg) + '\n');
const answer = {role: 'assistant', content: [{type: 'thinking', thinking: 'omit'}, {type: 'text', text: 'fixture answer'}]};
if (mode === 'timeout') setInterval(() => {}, 1000);
if (mode === 'overflow') process.stdout.write('x'.repeat(2048));
if (mode === 'failure') { process.stderr.write('No default model\nuntrusted-payload'); process.exitCode = 1; }
if (mode === 'json') {
  for await (const chunk of process.stdin) { void chunk; }
  send({type: 'message_end', message: answer});
  send({type: 'agent_end', messages: [answer]});
}
if (mode === 'rpc') {
  for await (const line of createInterface({input: process.stdin})) {
    const req = JSON.parse(line);
    if (req.type === 'get_state') send({id: req.id, type: 'response', command: 'get_state', success: true, data: {}});
    if (req.type === 'prompt') {
      send({type: 'response', id: req.id, command: 'prompt', success: true});
      send({type: 'agent_end', messages: [answer]});
      send({type: 'prompt_result', id: req.id, status: 'completed', agentInvoked: true, sessionSettled: true});
    }
  }
}
