import {fail, guard} from './errors.mjs';
import {classifyExit} from './child.mjs';
import {requireReply, requireTask} from './adapter.mjs';

function assistantText(message) {
  if (message?.role !== 'assistant') return null;
  if (message.stopReason === 'error' || message.errorMessage) fail(classifyExit(message.errorMessage ?? ''));
  if (message.stopReason === 'aborted') fail('CANCELLED');
  if (message.stopReason === 'toolUse' || !Array.isArray(message.content)) return null;
  const text = message.content.filter(p => p?.type === 'text' && typeof p.text === 'string')
    .map(p => p.text).join('');
  return requireReply(text);
}

// Consume only assistant text from a completed event. Never treat command
// acknowledgements, input echoes, tool output or reasoning as an agent reply.
export function eventReader({mode, prompt, requestId, handshakeOnly = false}) {
  const input = handshakeOnly ? undefined : requireTask(prompt);
  let last, completed, sent = false, acknowledged = false, yielded = false, settled = false;
  const stateId = requestId + '-state';
  // OMP 19.8.15 separates command acceptance, the turn's yield, and session
  // quiescence. A successful response alone does not mean the prompt succeeded.
  const ready = () => completed && acknowledged && yielded && settled;
  const maybeFinish = control => { if (ready()) control.finish(completed); };
  function onLine(line, control) {
    let msg;
    try { msg = JSON.parse(line); } catch { fail('PROTOCOL_ERROR'); }
    guard(msg && typeof msg.type === 'string', 'PROTOCOL_ERROR');
    if (msg.type === 'error') fail(classifyExit(msg.message ?? msg.error ?? ''));
    if (mode === 'rpc' && msg.type === 'response') {
      if (msg.id !== stateId && msg.id !== requestId) return;
      if (msg.success !== true) fail(classifyExit(msg.error ?? ''));
      if (msg.id === stateId && msg.command === 'get_state' && !sent) {
        guard(msg.data && typeof msg.data === 'object' && !Array.isArray(msg.data), 'PROTOCOL_ERROR');
        if (handshakeOnly) return control.finish({handshake: true});
        sent = true;
        control.write({id: requestId, type: 'prompt', message: input});
      } else if (sent && msg.id === requestId && msg.command === 'prompt') {
        guard(msg.data?.agentInvoked !== false, 'PROTOCOL_ERROR');
        acknowledged = true;
        maybeFinish(control);
      }
      return;
    }
    if (mode === 'rpc' && !sent) return;
    if (mode === 'rpc' && msg.type === 'prompt_result' && msg.id === requestId) {
      if (msg.status === 'aborted') fail('CANCELLED');
      if (msg.status !== 'completed') fail(classifyExit(msg.error ?? ''));
      guard(msg.agentInvoked === true, 'PROTOCOL_ERROR');
      yielded = true;
      settled ||= msg.sessionSettled === true;
      maybeFinish(control);
    }
    if (mode === 'rpc' && msg.type === 'session_settled' && sent) {
      settled = true;
      maybeFinish(control);
    }
    if (msg.type === 'message_end' && msg.message?.role === 'assistant') last = msg.message;
    if (msg.type === 'agent_end') {
      if (msg.yielded === false || (msg.yielded === undefined && msg.isTerminal === false)) {
        last = undefined;
        return;
      }
      const final = Array.isArray(msg.messages) ? msg.messages.findLast(m => m?.role === 'assistant') : null;
      // prompt_result acknowledges the yield, but may precede the text.
      if (!yielded || completed === undefined) {
        completed = assistantText(final ?? last);
        guard(completed, 'PROTOCOL_ERROR');
      }
      if (mode === 'rpc') maybeFinish(control);
    }
  }
  return {
    input: mode === 'rpc' ? {id: stateId, type: 'get_state'} : input,
    onLine,
    onExit() {
      guard(completed && (mode !== 'rpc' || ready()), 'PROTOCOL_ERROR');
      return completed;
    },
  };
}
