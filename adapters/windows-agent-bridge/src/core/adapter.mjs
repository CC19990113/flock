import {randomUUID} from 'node:crypto';
import {scratch} from './workspace.mjs';
import {BridgeError, guard, safeError} from './errors.mjs';
import {AGENTS} from '../config/schema.mjs';

export const ADAPTER_METHODS = Object.freeze([
  'discover', 'healthCheck', 'getStatus', 'sendTask', 'receiveReply',
  'getSessionId', 'handleError', 'start', 'stop', 'reconnect',
]);

export function requireTask(text) {
  guard(typeof text === 'string' && text.trim() && text.length <= 4096 && !/^\s*[!/]/m.test(text)
    && !/[\u0000-\u0008\u000b-\u001f\u007f@]|(?:password|authtoken|bearer|api[ _-]?key|cookie|secret|token)\b|[A-Za-z0-9_/-]{48,}/i.test(text),
  'TASK_REJECTED');
}

// A session is the lifetime of this object between start and stop. No session
// selected by an incoming request can refer to an existing user's directory.
export class AgentAdapter {
  #box;
  #sessionId = null;
  #pending;
  #transition;
  #summary;
  #hasSavedSession = false;
  constructor(id, settings, metadata) {
    guard(AGENTS.includes(id), 'UNKNOWN_MODULE');
    this.id = id;
    this.settings = Object.freeze({...settings});
    this.meta = metadata;
    this.#summary = {id, status: settings.enabled ? 'unknown' : 'disabled'};
  }
  ensureEnabled() { guard(this.settings.enabled, 'DISABLED'); }
  async discover() {
    this.ensureEnabled();
    if (this.#box || this.#transition) return this.getStatus();
    this.#transition = 'discovering';
    try { this.#summary = {id: this.id, ...await this.probe()}; }
    catch (err) { this.handleError(err); }
    finally { this.#transition = null; }
    return this.getStatus();
  }
  async healthCheck() { return this.discover(); }
  getStatus() { return structuredClone(this.#summary); }
  getSessionId() { return this.#sessionId; }
  handleError(error) {
    const safe = safeError(error);
    this.#summary = {...this.#summary, status: 'blocked', reason: safe.code};
    return safe;
  }
  async start() {
    this.ensureEnabled();
    guard(!this.#transition && !this.#pending, 'BUSY');
    if (this.#box) return this.getStatus();
    this.#transition = 'starting';
    try {
      const info = this.#summary.status === 'available' ? this.#summary : await this.probe();
      this.#summary = {id: this.id, ...info};
      guard(info.status === 'available', info.reason ?? 'INTERFACE_UNVERIFIED');
      this.#box = scratch();
      this.#sessionId = randomUUID();
      this.#summary.status = 'ready';
      return this.getStatus();
    } catch (err) {
      if (this.#summary.status === 'not_installed') throw safeError(err);
      throw this.handleError(err);
    } finally { this.#transition = null; }
  }
  async sendTask(text, {session = 'ephemeral'} = {}) {
    this.ensureEnabled();
    guard(this.#box, 'NOT_STARTED');
    guard(!this.#pending && !this.#transition, 'BUSY');
    requireTask(text);
    guard(session === 'ephemeral' || (this.id === 'omp' && this.#summary.canResume
      && ((session === 'new' && !this.#hasSavedSession) || (session === 'resume' && this.#hasSavedSession))), 'INVALID_ARGUMENT');
    const controller = new AbortController();
    const id = randomUUID();
    const context = {box: this.#box, sessionId: this.#sessionId, session, signal: controller.signal};
    this.#summary.status = 'busy';
    delete this.#summary.reason;
    // Collect a bounded outcome even if the caller hasn't yet called receiveReply.
    const outcome = Promise.resolve().then(() => this.execute(text, context)).then(reply => {
      guard(typeof reply === 'string' && reply.length > 0 && reply.length <= 32768, 'PROTOCOL_ERROR');
      if (session === 'new') this.#hasSavedSession = true;
      return {reply};
    }).catch(err => ({error: safeError(err)}));
    this.#pending = {id, outcome, controller, receiving: false};
    return id;
  }
  async receiveReply(id) {
    this.ensureEnabled();
    const pending = this.#pending;
    guard(pending && pending.id === id && !pending.receiving, 'NOT_READY');
    pending.receiving = true;
    const {reply, error} = await pending.outcome;
    if (pending !== this.#pending || pending.controller.signal.aborted) throw new BridgeError('CANCELLED');
    this.#pending = null;
    if (error) throw this.handleError(error);
    this.#summary.status = 'ready';
    return {id, sessionId: this.#sessionId, text: reply};
  }
  async stop() {
    guard(!this.#transition, 'BUSY');
    this.#transition = 'stopping';
    try {
      const pending = this.#pending;
      if (pending) {
        pending.controller.abort();
        await pending.outcome;
        this.#pending = null;
      }
      this.#box?.cleanup();
      this.#box = undefined;
      this.#sessionId = null;
      this.#hasSavedSession = false;
      this.#summary = {id: this.id, status: this.settings.enabled ? 'stopped' : 'disabled'};
      return this.getStatus();
    } finally { this.#transition = null; }
  }
  async reconnect() { await this.stop(); return this.start(); }
}
