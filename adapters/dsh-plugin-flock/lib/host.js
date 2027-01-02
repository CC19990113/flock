/**
 * Cordis host plugin for Flock (`dsh-plugin-flock`).
 *
 * Bridges DeepSeek Harness (DSH Desktop) to `flockd` over WebSocket
 * (`/ws/adapter/dsh`) and HTTP (`/api/v1/*`):
 * - Handles Hub RPC requests: `list_sessions`, `create_session`, `inject_prompt`,
 *   and `cancel_session`.
 * - Forwards DSH `agent/assistant-stream` (`text-delta` only, flushing only on
 *   `frame.type === 'end'`), `approval/request`, and `user-questions/request`
 *   events (unconditionally delegating via `next()`).
 * - Registers native DSH tools (`flock_roster`, `flock_list_sessions`,
 *   `flock_send`, `flock_wait_inbox`, `flock_room_history`, `flock_sessiongraph`,
 *   `flock_mcp_list`, `flock_mcp_schema`, `flock_mcp_call`, `flock_goal`,
 *   `flock_workspace`) that
 *   extract `exec.agent` session IDs.
 *
 * HARD RULE — Zero-Interference Invariant:
 * NEVER call `sessionController.selectModel`, NEVER mutate user workspace titles,
 * and NEVER touch model, provider, Magpie settings, or API keys.
 *
 * @module dsh-plugin-flock/host
 */
import { randomUUID } from 'node:crypto';
import { readStreamFrame, sessionIdOf, } from "./services.js";
import { registerFlockTools } from "./tools.js";
import { FlockWsClient, describeError, resolveFlockHttpUrl, resolveFlockWsUrl, } from "./ws-client.js";
/** Cordis plugin name. */
export const name = 'dsh-plugin-flock';
/** Host services required by this plugin. */
export const inject = ['sessionController', 'sessions', 'workspaceRegistry', 'tools'];
function isSubagentHeader(origin, parentSession, delegationDepth) {
    if (typeof origin === 'string' && origin.trim().toLowerCase() === 'subagent') {
        return true;
    }
    if (typeof parentSession === 'string' && parentSession.trim().length > 0) {
        return true;
    }
    return typeof delegationDepth === 'number' && Number.isFinite(delegationDepth) && delegationDepth > 0;
}
/** Normalize a timestamp (epoch ms or seconds) to Unix seconds. */
export function normalizeUnixSeconds(raw) {
    if (typeof raw !== 'number' || !Number.isFinite(raw) || raw <= 0) {
        return Math.floor(Date.now() / 1000);
    }
    return raw > 1e11 ? Math.floor(raw / 1000) : Math.floor(raw);
}
function normalizeRunState(raw) {
    if (typeof raw !== 'string')
        return undefined;
    switch (raw.toLowerCase()) {
        case 'idle':
            return 'idle';
        case 'busy':
            return 'busy';
        case 'waiting_approval':
        case 'waitingapproval':
            return 'waiting_approval';
        case 'offline':
            return 'offline';
        default:
            return undefined;
    }
}
function asRecord(value) {
    if (typeof value === 'object' && value !== null) {
        return value;
    }
    return {};
}
function optionalString(value) {
    return typeof value === 'string' && value.trim().length > 0 ? value.trim() : undefined;
}
function extractEventSessionId(arg) {
    if (typeof arg === 'string')
        return optionalString(arg);
    if (typeof arg === 'object' && arg !== null) {
        const rec = arg;
        const direct = optionalString(rec.sessionId) ??
            optionalString(rec.session_id) ??
            optionalString(rec.id) ??
            sessionIdOf(rec.agent);
        if (direct !== undefined)
            return direct;
        if (typeof rec.session === 'object' && rec.session !== null) {
            return optionalString(rec.session.id);
        }
    }
    return undefined;
}
function isSubagentPayload(payload) {
    if (typeof payload !== 'object' || payload === null)
        return false;
    const rec = payload;
    const header = typeof rec.header === 'object' && rec.header !== null
        ? rec.header
        : rec;
    const depth = typeof header.delegationDepth === 'number'
        ? header.delegationDepth
        : typeof rec.delegationDepth === 'number'
            ? rec.delegationDepth
            : undefined;
    return isSubagentHeader(optionalString(header.origin) ?? optionalString(rec.origin), optionalString(header.parentSession) ?? optionalString(rec.parentSession), depth);
}
const DEFAULT_SNAPSHOT_DEBOUNCE_MS = 250;
const DEFAULT_TOOL_STEP_END_FALLBACK_MS = 4_000;
export class FlockRuntime {
    #ctx;
    #peerId;
    #wsClient;
    #httpUrl;
    #authToken;
    #requestTimeoutMs;
    #snapshotDebounceMs;
    #toolStepEndFallbackMs;
    #fetchImpl;
    #onLog;
    #turns = new Map();
    #sessionMeta = new Map();
    #pendingFlockTurns = new Map();
    #sessionRunning = new Set();
    #deferredEndTimers = new Map();
    #snapshotDebounceTimer;
    #stopped = false;
    constructor(ctx, config = {}, internals = {}) {
        this.#ctx = ctx;
        this.#peerId = config.peerId?.trim() || 'dsh';
        this.#httpUrl = resolveFlockHttpUrl(config.httpUrl);
        this.#authToken = config.authToken;
        this.#requestTimeoutMs = config.requestTimeoutMs;
        this.#snapshotDebounceMs = Math.max(0, config.snapshotDebounceMs ?? DEFAULT_SNAPSHOT_DEBOUNCE_MS);
        this.#toolStepEndFallbackMs = Math.max(0, config.toolStepEndFallbackMs ?? DEFAULT_TOOL_STEP_END_FALLBACK_MS);
        this.#fetchImpl = internals.fetchImpl;
        this.#onLog = internals.onLog;
        this.#wsClient = new FlockWsClient({
            url: resolveFlockWsUrl(config.wsUrl, this.#peerId),
            peerId: this.#peerId,
            authToken: this.#authToken,
            initialBackoffMs: config.initialBackoffMs,
            maxBackoffMs: config.maxBackoffMs,
            pingIntervalMs: config.pingIntervalMs,
            pongTimeoutMs: config.pongTimeoutMs,
            onLog: this.#onLog,
            onConnected: async () => {
                await this.publishSessionsSnapshot();
            },
            onRpcRequest: async (req) => await this.handleRpcRequest(req),
        });
    }
    get wsClient() {
        return this.#wsClient;
    }
    start() {
        this.#stopped = false;
        this.#wsClient.start();
    }
    stop() {
        this.#stopped = true;
        if (this.#snapshotDebounceTimer !== undefined) {
            clearTimeout(this.#snapshotDebounceTimer);
            this.#snapshotDebounceTimer = undefined;
        }
        for (const timer of this.#deferredEndTimers.values()) {
            clearTimeout(timer);
        }
        this.#deferredEndTimers.clear();
        this.#wsClient.stop();
        this.#turns.clear();
        this.#pendingFlockTurns.clear();
        this.#sessionMeta.clear();
        this.#sessionRunning.clear();
    }
    scheduleSessionsSnapshot() {
        if (this.#stopped)
            return;
        if (this.#snapshotDebounceTimer !== undefined) {
            clearTimeout(this.#snapshotDebounceTimer);
        }
        this.#snapshotDebounceTimer = setTimeout(() => {
            this.#snapshotDebounceTimer = undefined;
            if (this.#stopped || !this.#wsClient.connected)
                return;
            void this.publishSessionsSnapshot();
        }, this.#snapshotDebounceMs);
        this.#snapshotDebounceTimer.unref?.();
    }
    onSessionCreated(payload) {
        if (isSubagentPayload(payload))
            return;
        const sessionId = extractEventSessionId(payload);
        if (sessionId !== undefined && this.#isSubagentSession(sessionId))
            return;
        this.scheduleSessionsSnapshot();
    }
    onSessionAdded(payload) {
        if (isSubagentPayload(payload))
            return;
        const sessionId = extractEventSessionId(payload);
        if (sessionId !== undefined && this.#isSubagentSession(sessionId))
            return;
        this.scheduleSessionsSnapshot();
    }
    onSessionRemoved(payload) {
        const sessionId = extractEventSessionId(payload);
        if (sessionId !== undefined) {
            this.#clearDeferredEndTimer(sessionId);
            this.#turns.delete(sessionId);
            this.#pendingFlockTurns.delete(sessionId);
            this.#sessionMeta.delete(sessionId);
            this.#sessionRunning.delete(sessionId);
        }
        this.scheduleSessionsSnapshot();
    }
    onSessionArchived(payload) {
        const sessionId = extractEventSessionId(payload);
        if (sessionId !== undefined) {
            this.#clearDeferredEndTimer(sessionId);
            this.#turns.delete(sessionId);
            this.#pendingFlockTurns.delete(sessionId);
            this.#sessionMeta.delete(sessionId);
            this.#sessionRunning.delete(sessionId);
        }
        this.scheduleSessionsSnapshot();
    }
    #clearDeferredEndTimer(sessionId) {
        const existing = this.#deferredEndTimers.get(sessionId);
        if (existing !== undefined) {
            clearTimeout(existing);
            this.#deferredEndTimers.delete(sessionId);
        }
    }
    #finalizeTurn(sessionId) {
        this.#clearDeferredEndTimer(sessionId);
        const turn = this.#turns.get(sessionId);
        // A tool call may only be a progress update or a question to another
        // session. The Hub reconciles an injected turn's native result.
        const content = turn?.localSend || turn?.reportedGoal ? '' : (turn?.buffer ?? '');
        const roomId = turn?.roomId;
        this.#turns.delete(sessionId);
        if (roomId !== undefined) {
            this.#wsClient.send({
                type: 'turn_completed',
                peer_id: this.#peerId,
                session_id: sessionId,
                room_id: roomId,
                ...(turn?.requestId ? { request_id: turn.requestId } : {}),
                ...(turn?.messageId ? { message_id: turn.messageId } : {}),
                ...(turn?.usage ? { token_usage: turn.usage } : {}),
                content,
            });
        }
        const stillQueuedOrRunning = this.#sessionRunning.has(sessionId) ||
            (this.#pendingFlockTurns.get(sessionId)?.length ?? 0) > 0;
        this.#emitSessionState(sessionId, stillQueuedOrRunning ? 'busy' : 'idle');
    }
    #scheduleDeferredFinalize(sessionId) {
        this.#clearDeferredEndTimer(sessionId);
        const timer = setTimeout(() => {
            this.#deferredEndTimers.delete(sessionId);
            if (this.#stopped || this.#sessionRunning.has(sessionId))
                return;
            const active = this.#turns.get(sessionId);
            if (active !== undefined && active.pendingToolCalls.size === 0) {
                this.#finalizeTurn(sessionId);
            }
        }, this.#toolStepEndFallbackMs);
        timer.unref?.();
        this.#deferredEndTimers.set(sessionId, timer);
    }
    onSessionStatus(sessionIdRaw, isRunningRaw) {
        const sessionId = extractEventSessionId(sessionIdRaw);
        if (sessionId === undefined || this.#isSubagentSession(sessionId))
            return;
        let isRunning = typeof isRunningRaw === 'boolean' ? isRunningRaw : undefined;
        if (isRunning === undefined && typeof sessionIdRaw === 'object' && sessionIdRaw !== null) {
            const rec = sessionIdRaw;
            if (typeof rec.isRunning === 'boolean') {
                isRunning = rec.isRunning;
            }
            else if (typeof rec.running === 'boolean') {
                isRunning = rec.running;
            }
            else if (typeof rec.status === 'string') {
                const lower = rec.status.toLowerCase();
                if (lower === 'running' || lower === 'busy')
                    isRunning = true;
                else if (lower === 'idle' || lower === 'stopped')
                    isRunning = false;
            }
        }
        if (isRunning === undefined)
            return;
        if (isRunning) {
            this.#sessionRunning.add(sessionId);
            this.#clearDeferredEndTimer(sessionId);
            const prev = this.#sessionMeta.get(sessionId);
            if (prev?.runState !== 'waiting_approval') {
                this.#emitSessionState(sessionId, 'busy');
            }
            return;
        }
        this.#sessionRunning.delete(sessionId);
        const turn = this.#turns.get(sessionId);
        if (turn !== undefined) {
            if (turn.pendingToolCalls.size > 0) {
                // An idle event can precede the last tool result, with no later end.
                turn.sawEndFrame = true;
                return;
            }
            if (turn.stepHadToolCall && this.#toolStepEndFallbackMs > 0) {
                this.#scheduleDeferredFinalize(sessionId);
                return;
            }
            this.#finalizeTurn(sessionId);
        }
        else {
            this.#clearDeferredEndTimer(sessionId);
            const hasQueued = (this.#pendingFlockTurns.get(sessionId)?.length ?? 0) > 0;
            this.#emitSessionState(sessionId, hasQueued ? 'busy' : 'idle');
        }
    }
    #abortActiveTurn(sessionId, reason) {
        this.#clearDeferredEndTimer(sessionId);
        this.#sessionRunning.delete(sessionId);
        // The host can fail an accepted injection before sending a start frame.
        const turn = this.#turns.get(sessionId) ??
            (this.#pendingFlockTurns.has(sessionId) ? this.#ensureTurn(sessionId) : undefined);
        if (turn?.roomId !== undefined) {
            const trimmedReason = reason?.trim();
            this.#sendStreamDelta(sessionId, turn, {
                kind: 'status',
                delta: trimmedReason && trimmedReason.length > 0 ? trimmedReason : 'Turn failed',
                is_error: true,
            });
        }
        this.#turns.delete(sessionId);
        this.#emitSessionState(sessionId, 'idle', turn?.requestId);
    }
    onSessionError(payload, err) {
        const sessionId = extractEventSessionId(payload);
        if (sessionId === undefined || this.#isSubagentSession(sessionId))
            return;
        const reason = err !== undefined ? describeError(err) : undefined;
        if (reason !== undefined) {
            this.#onLog?.(`api-session/error for ${sessionId}: ${reason}`);
        }
        this.#abortActiveTurn(sessionId, reason);
    }
    registerTools() {
        return registerFlockTools(this.#ctx.tools, {
            httpUrl: this.#httpUrl,
            peerId: this.#peerId,
            authToken: this.#authToken,
            requestTimeoutMs: this.#requestTimeoutMs,
            fetchImpl: this.#fetchImpl,
            onLog: this.#onLog,
            onFlockSendSuccess: (info) => {
                if (info.sessionId) {
                    this.bindSessionToFlockRoom(info.sessionId, info.roomId, info.messageId);
                }
            },
            onGoalReportSuccess: (sessionId) => {
                if (sessionId) {
                    const turn = this.#turns.get(sessionId);
                    if (turn !== undefined) {
                        turn.reportedGoal = true;
                    }
                }
            },
        });
    }
    bindSessionToFlockRoom(sessionId, roomId, messageId) {
        const trimmedRoom = roomId.trim();
        if (!trimmedRoom)
            return;
        const turn = this.#turns.get(sessionId);
        // Outbound tools must never replace the inbound room or parent.
        if (turn !== undefined && turn.requestId === undefined) {
            turn.roomId = trimmedRoom;
            turn.localSend = true;
            if (messageId !== undefined && messageId.trim().length > 0) {
                turn.messageId = messageId.trim();
            }
        }
    }
    async listSessions() {
        const raw = await this.#ctx.sessionController.list({}, new AbortController().signal);
        const items = Array.isArray(raw)
            ? raw
            : typeof raw === 'object' && raw !== null && 'items' in raw && Array.isArray(raw.items)
                ? raw.items
                : [];
        const archived = new Set(this.#ctx.workspaceRegistry?.archivedSessionIds ?? []);
        const activeIds = new Set();
        const result = [];
        for (const item of items) {
            if (!item || typeof item.sessionId !== 'string' || !item.sessionId)
                continue;
            if (archived.has(item.sessionId))
                continue;
            const liveHeader = this.#ctx.sessions.get(item.sessionId)?.header;
            const delegationDepth = typeof item.delegationDepth === 'number'
                ? item.delegationDepth
                : liveHeader?.delegationDepth;
            if (isSubagentHeader(optionalString(item.origin) ?? optionalString(liveHeader?.origin), optionalString(item.parentSession) ?? optionalString(liveHeader?.parentSession), delegationDepth)) {
                continue;
            }
            activeIds.add(item.sessionId);
            const tracked = this.#sessionMeta.get(item.sessionId);
            const workspacePath = optionalString(item.workspacePath) ??
                optionalString(item.cwd) ??
                optionalString(liveHeader?.cwd) ??
                tracked?.workspacePath;
            const title = optionalString(item.title) ?? optionalString(liveHeader?.title) ?? tracked?.title;
            const summary = optionalString(item.summary) ?? tracked?.summary;
            const baseRunState = tracked?.runState ?? normalizeRunState(item.runState) ?? 'idle';
            const hasActiveOrPendingTurn = this.#sessionRunning.has(item.sessionId) ||
                this.#turns.has(item.sessionId) ||
                this.#deferredEndTimers.has(item.sessionId) ||
                (this.#pendingFlockTurns.get(item.sessionId)?.length ?? 0) > 0;
            const runState = baseRunState === 'waiting_approval'
                ? 'waiting_approval'
                : hasActiveOrPendingTurn
                    ? 'busy'
                    : baseRunState;
            result.push({
                peer_id: this.#peerId,
                session_id: item.sessionId,
                ...(title !== undefined ? { title } : {}),
                ...(workspacePath !== undefined ? { workspace_path: workspacePath } : {}),
                run_state: runState,
                updated_at: normalizeUnixSeconds(item.updatedAt),
                ...(summary !== undefined ? { summary } : {}),
            });
        }
        // Prune stale metadata for sessions that no longer appear in DSH's active list.
        for (const sessionId of this.#sessionMeta.keys()) {
            if (!activeIds.has(sessionId) &&
                !this.#turns.has(sessionId) &&
                !this.#pendingFlockTurns.has(sessionId)) {
                this.#sessionMeta.delete(sessionId);
            }
        }
        return result;
    }
    async publishSessionsSnapshot() {
        try {
            const sessions = await this.listSessions();
            this.#wsClient.send({
                type: 'sessions_snapshot',
                peer_id: this.#peerId,
                sessions,
            });
        }
        catch (error) {
            this.#onLog?.(`publishSessionsSnapshot failed: ${describeError(error)}`);
        }
    }
    async handleRpcRequest(req) {
        const params = asRecord(req.params);
        switch (req.method) {
            case 'list_sessions': {
                return await this.listSessions();
            }
            case 'create_session': {
                return await this.#createSession(params);
            }
            case 'inject_prompt': {
                return await this.#injectPrompt(params);
            }
            case 'cancel_session': {
                return await this.#cancelSession(params);
            }
            default:
                throw new Error(`Unsupported RPC method: ${req.method}`);
        }
    }
    async #createSession(params) {
        const requestedSessionId = optionalString(params.session_id) ?? optionalString(params.sessionId);
        const explicitWorkspaceId = optionalString(params.workspace_id) ?? optionalString(params.workspaceId);
        const cwd = optionalString(params.cwd) ?? optionalString(params.workspace_path);
        const title = optionalString(params.title);
        let resolvedWorkspaceId = explicitWorkspaceId;
        let resolvedWorkspacePath = explicitWorkspaceId === undefined
            ? cwd
            : this.#ctx.workspaceRegistry?.get(explicitWorkspaceId)?.path;
        if (resolvedWorkspaceId === undefined && cwd !== undefined && this.#ctx.workspaceRegistry !== undefined) {
            const existing = await this.#ctx.workspaceRegistry.resolveByPath(cwd);
            const workspace = existing ?? (await this.#ctx.workspaceRegistry.create(cwd));
            resolvedWorkspaceId = workspace.id;
            resolvedWorkspacePath = workspace.path;
            // Zero-Interference: NEVER call workspace.setTitle(title) on user workspaces!
        }
        // CRITICAL INVARIANT: sessionController.create accepts `workspaceId` OR `cwd`, NEVER both!
        // Also NEVER pass or call `selectModel`.
        const createRequest = resolvedWorkspaceId !== undefined
            ? {
                ...(requestedSessionId !== undefined ? { sessionId: requestedSessionId } : {}),
                workspaceId: resolvedWorkspaceId,
            }
            : cwd !== undefined
                ? {
                    ...(requestedSessionId !== undefined ? { sessionId: requestedSessionId } : {}),
                    cwd,
                }
                : {
                    ...(requestedSessionId !== undefined ? { sessionId: requestedSessionId } : {}),
                };
        const created = await this.#ctx.sessionController.create(createRequest);
        if (title !== undefined && typeof this.#ctx.sessionController.rename === 'function') {
            try {
                await this.#ctx.sessionController.rename({ sessionId: created.sessionId, title });
            }
            catch (error) {
                this.#onLog?.(`sessionController.rename failed for ${created.sessionId}: ${describeError(error)}`);
            }
        }
        const header = this.#ctx.sessions.get(created.sessionId)?.header;
        // Let the Hub check the native checkout before it sends the first prompt.
        const finalWorkspacePath = optionalString(header?.cwd) ?? resolvedWorkspacePath;
        const finalTitle = title ?? optionalString(header?.title);
        this.#sessionMeta.set(created.sessionId, {
            runState: 'idle',
            ...(finalTitle !== undefined ? { title: finalTitle } : {}),
            ...(finalWorkspacePath !== undefined ? { workspacePath: finalWorkspacePath } : {}),
        });
        const sessionRef = {
            peer_id: this.#peerId,
            session_id: created.sessionId,
            ...(finalTitle !== undefined ? { title: finalTitle } : {}),
            ...(finalWorkspacePath !== undefined ? { workspace_path: finalWorkspacePath } : {}),
            run_state: 'idle',
            updated_at: normalizeUnixSeconds(),
        };
        this.#emitSessionState(created.sessionId, 'idle');
        return sessionRef;
    }
    async #injectPrompt(params) {
        const sessionId = optionalString(params.session_id) ?? optionalString(params.sessionId);
        if (sessionId === undefined) {
            throw new Error('inject_prompt requires session_id');
        }
        const text = typeof params.text === 'string'
            ? params.text
            : typeof params.content === 'string'
                ? params.content
                : '';
        if (!text) {
            throw new Error('inject_prompt requires non-empty text');
        }
        const requestId = optionalString(params.request_id) ??
            optionalString(params.requestId) ??
            `flock-${randomUUID()}`;
        const roomId = optionalString(params.room_id) ?? optionalString(params.roomId);
        const messageId = optionalString(params.message_id) ?? optionalString(params.messageId);
        let queuedTurn;
        if (roomId !== undefined) {
            queuedTurn = { requestId, roomId, ...(messageId !== undefined ? { messageId } : {}) };
            const queue = this.#pendingFlockTurns.get(sessionId) ?? [];
            queue.push(queuedTurn);
            this.#pendingFlockTurns.set(sessionId, queue);
        }
        // ALWAYS use mode: 'queue' so we NEVER interrupt an in-flight DSH turn.
        try {
            await this.#ctx.sessionController.prompt({
                requestId,
                sessionId,
                mode: 'queue',
                content: [{ type: 'text', text }],
            }, new AbortController().signal);
        }
        catch (error) {
            if (queuedTurn !== undefined) {
                const queue = this.#pendingFlockTurns.get(sessionId);
                if (queue !== undefined) {
                    const idx = queue.lastIndexOf(queuedTurn);
                    if (idx !== -1)
                        queue.splice(idx, 1);
                    if (queue.length === 0)
                        this.#pendingFlockTurns.delete(sessionId);
                }
            }
            throw error;
        }
        // Mark session busy immediately upon prompt acceptance so a fast list_sessions RPC
        // before DSH emits its `start` frame never clobbers optimistic Busy back to Idle.
        const header = this.#ctx.sessions.get(sessionId)?.header;
        const prev = this.#sessionMeta.get(sessionId);
        // A short turn can also finish before prompt() resolves. A late ACK
        // must not resurrect a completed or failed turn in later snapshots.
        const pendingOrActive = queuedTurn === undefined ||
            this.#pendingFlockTurns.get(sessionId)?.includes(queuedTurn) ||
            this.#turns.get(sessionId)?.requestId === requestId;
        if (pendingOrActive && prev?.runState !== 'waiting_approval') {
            const title = prev?.title ?? optionalString(header?.title);
            const workspacePath = optionalString(header?.cwd) ?? prev?.workspacePath;
            const summary = prev?.summary;
            this.#sessionMeta.set(sessionId, {
                runState: 'busy',
                ...(title !== undefined ? { title } : {}),
                ...(workspacePath !== undefined ? { workspacePath } : {}),
                ...(summary !== undefined ? { summary } : {}),
            });
        }
        return {
            accepted: true,
            session_id: sessionId,
            request_id: requestId,
        };
    }
    async #cancelSession(params) {
        const sessionId = optionalString(params.session_id) ?? optionalString(params.sessionId);
        if (sessionId === undefined) {
            throw new Error('cancel_session requires session_id');
        }
        await this.#ctx.sessionController.cancel({ sessionId });
        this.#clearDeferredEndTimer(sessionId);
        this.#sessionRunning.delete(sessionId);
        this.#turns.delete(sessionId);
        this.#pendingFlockTurns.delete(sessionId);
        this.#emitSessionState(sessionId, 'idle');
        return { cancelled: true, session_id: sessionId };
    }
    #shiftPendingFlockTurn(sessionId) {
        const queue = this.#pendingFlockTurns.get(sessionId);
        if (queue === undefined || queue.length === 0)
            return undefined;
        const pending = queue.shift();
        if (queue.length === 0) {
            this.#pendingFlockTurns.delete(sessionId);
        }
        return pending;
    }
    #ensureTurn(sessionId) {
        let turn = this.#turns.get(sessionId);
        if (turn === undefined) {
            const pending = this.#shiftPendingFlockTurn(sessionId);
            turn = {
                started: true,
                buffer: '',
                ...pending,
                toolNames: new Map(),
                pendingToolCalls: new Set(),
                stepHadToolCall: false,
                sawEndFrame: false,
            };
            this.#turns.set(sessionId, turn);
        }
        else if (!turn.started) {
            turn.started = true;
        }
        return turn;
    }
    #activeFlockRoomId(sessionId) {
        const active = this.#turns.get(sessionId);
        return active ? active.roomId : this.#pendingFlockTurns.get(sessionId)?.[0]?.roomId;
    }
    #isSubagentSession(sessionId) {
        const header = this.#ctx.sessions.get(sessionId)?.header;
        return isSubagentHeader(header?.origin, header?.parentSession, header?.delegationDepth);
    }
    #sendStreamDelta(sessionId, turn, fields) {
        if (turn.roomId === undefined)
            return;
        this.#wsClient.send({
            type: 'stream_delta',
            peer_id: this.#peerId,
            session_id: sessionId,
            room_id: turn.roomId,
            ...(turn.messageId !== undefined ? { message_id: turn.messageId } : {}),
            ...(turn.requestId !== undefined ? { request_id: turn.requestId } : {}),
            ...fields,
        });
    }
    onAssistantFrame(payload) {
        const parsed = readStreamFrame(payload);
        const sessionId = parsed.sessionId;
        if (sessionId === undefined)
            return;
        if (this.#isSubagentSession(sessionId))
            return;
        let turn = this.#turns.get(sessionId);
        this.#clearDeferredEndTimer(sessionId);
        if (parsed.started) {
            // If the session is mid multi-step agent loop (api-session/status running OR continuing
            // after a tool-calling step), keep the active turn & room binding intact across steps!
            const continuingMultiStep = turn !== undefined &&
                (this.#sessionRunning.has(sessionId) || (turn.sawEndFrame && turn.stepHadToolCall));
            if (continuingMultiStep && turn !== undefined) {
                turn.started = true;
                turn.stepHadToolCall = false;
                turn.sawEndFrame = false;
            }
            else {
                if (turn !== undefined) {
                    this.#turns.delete(sessionId);
                }
                this.#ensureTurn(sessionId);
            }
            this.#emitSessionState(sessionId, 'busy');
            return;
        }
        if (parsed.failed) {
            if (parsed.error !== undefined) {
                this.#onLog?.(`assistant stream error for ${sessionId}: ${parsed.error}`);
            }
            this.#abortActiveTurn(sessionId, parsed.error);
            return;
        }
        if (parsed.usage !== undefined) {
            // A step may report usage and then repeat it in its finish frame.
            // Keep the authoritative snapshot for this session only.
            turn ??= this.#ensureTurn(sessionId);
            turn.usage = parsed.usage;
        }
        if (parsed.completed) {
            if (turn !== undefined) {
                turn.sawEndFrame = true;
            }
            // Do NOT prematurely finalize turn_completed + idle while DSH's outer session loop is
            // still running (`api-session/status`) or while tool calls from this step are in flight.
            if (this.#sessionRunning.has(sessionId) ||
                (turn !== undefined && turn.pendingToolCalls.size > 0)) {
                return;
            }
            if (turn !== undefined && turn.stepHadToolCall && this.#toolStepEndFallbackMs > 0) {
                this.#scheduleDeferredFinalize(sessionId);
                return;
            }
            this.#finalizeTurn(sessionId);
            return;
        }
        const ensureActiveTurn = () => {
            const wasActive = turn !== undefined && turn.started;
            const active = this.#ensureTurn(sessionId);
            if (!wasActive)
                this.#emitSessionState(sessionId, 'busy');
            return active;
        };
        if (parsed.thinking !== undefined) {
            const active = ensureActiveTurn();
            this.#sendStreamDelta(sessionId, active, {
                kind: 'thinking',
                delta: parsed.thinking,
            });
            return;
        }
        if (parsed.toolCall !== undefined) {
            const active = ensureActiveTurn();
            active.stepHadToolCall = true;
            if (parsed.toolCall.callId !== undefined) {
                active.toolNames.set(parsed.toolCall.callId, parsed.toolCall.name);
                active.pendingToolCalls.add(parsed.toolCall.callId);
            }
            this.#sendStreamDelta(sessionId, active, {
                kind: 'tool_call',
                delta: '',
                ...(parsed.toolCall.callId !== undefined ? { call_id: parsed.toolCall.callId } : {}),
                tool_name: parsed.toolCall.name,
                ...(parsed.toolCall.input !== undefined ? { tool_input: parsed.toolCall.input } : {}),
            });
            return;
        }
        if (parsed.toolInputDelta !== undefined) {
            const active = ensureActiveTurn();
            active.stepHadToolCall = true;
            const toolName = parsed.toolInputDelta.callId !== undefined
                ? active.toolNames.get(parsed.toolInputDelta.callId)
                : undefined;
            this.#sendStreamDelta(sessionId, active, {
                kind: 'tool_call',
                delta: '',
                ...(parsed.toolInputDelta.callId !== undefined
                    ? { call_id: parsed.toolInputDelta.callId }
                    : {}),
                ...(toolName !== undefined ? { tool_name: toolName } : {}),
                tool_input: parsed.toolInputDelta.delta,
            });
            return;
        }
        if (parsed.toolResult !== undefined) {
            const active = ensureActiveTurn();
            active.stepHadToolCall = true;
            if (parsed.toolResult.callId !== undefined) {
                active.pendingToolCalls.delete(parsed.toolResult.callId);
            }
            const toolName = parsed.toolResult.name ??
                (parsed.toolResult.callId !== undefined
                    ? active.toolNames.get(parsed.toolResult.callId)
                    : undefined);
            this.#sendStreamDelta(sessionId, active, {
                kind: 'tool_result',
                delta: '',
                ...(parsed.toolResult.callId !== undefined ? { call_id: parsed.toolResult.callId } : {}),
                ...(toolName !== undefined ? { tool_name: toolName } : {}),
                tool_output: parsed.toolResult.output,
                ...(parsed.toolResult.isError !== undefined ? { is_error: parsed.toolResult.isError } : {}),
            });
            if (active.sawEndFrame && active.pendingToolCalls.size === 0 && !this.#sessionRunning.has(sessionId)) {
                if (this.#toolStepEndFallbackMs > 0)
                    this.#scheduleDeferredFinalize(sessionId);
                else
                    this.#finalizeTurn(sessionId);
            }
            return;
        }
        if (parsed.text !== undefined) {
            const active = ensureActiveTurn();
            active.buffer += parsed.text;
            if (active.pendingToolCalls.size === 0) {
                active.stepHadToolCall = false;
            }
            this.#sendStreamDelta(sessionId, active, {
                kind: 'text',
                delta: parsed.text,
            });
            return;
        }
        // For `block-start`, `block-end`, `finish`, `usage`, etc.:
        // Mark busy if a turn started without an explicit `start` frame, and NEVER
        // flush on `finish` or `block-end`.
        if (parsed.chunkType !== undefined && turn === undefined) {
            this.#ensureTurn(sessionId);
            this.#emitSessionState(sessionId, 'busy');
        }
    }
    async #runBlockedWaterfall(sessionId, reason, requestId, next) {
        const isSubagent = sessionId !== undefined && this.#isSubagentSession(sessionId);
        const roomId = sessionId !== undefined && !isSubagent ? this.#activeFlockRoomId(sessionId) : undefined;
        if (sessionId !== undefined && !isSubagent) {
            if (roomId !== undefined) {
                this.#notifyApprovalBlocked(sessionId, roomId, reason, requestId);
            }
            else {
                this.#emitSessionState(sessionId, 'waiting_approval');
            }
        }
        try {
            const outcome = await next();
            if (sessionId !== undefined && !isSubagent && this.#turns.has(sessionId)) {
                this.#emitSessionState(sessionId, 'busy');
            }
            return outcome;
        }
        catch (error) {
            if (sessionId !== undefined && !isSubagent) {
                this.#turns.delete(sessionId);
                this.#emitSessionState(sessionId, 'idle');
            }
            throw error;
        }
    }
    approvalListener() {
        return async (request, next) => {
            const record = asRecord(request);
            const sessionId = sessionIdOf(record.agent);
            const toolName = optionalString(record.toolName);
            const detail = optionalString(record.displayReason) ??
                optionalString(record.reason) ??
                optionalString(record.command);
            const requestId = optionalString(record.requestId) ?? optionalString(record.id);
            const reason = `Approval required${toolName ? ` for ${toolName}` : ''}${detail ? `: ${detail}` : ''}`;
            return await this.#runBlockedWaterfall(sessionId, reason, requestId, next);
        };
    }
    questionListener() {
        return async (request, next) => {
            const record = asRecord(request);
            const sessionId = sessionIdOf(record.agent);
            const questions = Array.isArray(record.questions) ? record.questions : [];
            const firstQuestion = questions.length > 0 ? asRecord(questions[0]) : undefined;
            const promptText = optionalString(firstQuestion?.header) ??
                optionalString(firstQuestion?.question) ??
                optionalString(firstQuestion?.prompt);
            const requestId = optionalString(record.requestId) ?? optionalString(record.id);
            const reason = `User input required (${questions.length || 1} question${questions.length === 1 ? '' : 's'})${promptText ? `: ${promptText}` : ''}`;
            return await this.#runBlockedWaterfall(sessionId, reason, requestId, next);
        };
    }
    #notifyApprovalBlocked(sessionId, roomId, reason, requestId) {
        this.#wsClient.send({
            type: 'approval_blocked',
            peer_id: this.#peerId,
            session_id: sessionId,
            room_id: roomId,
            reason,
            ...(requestId !== undefined ? { request_id: requestId } : {}),
        });
        this.#emitSessionState(sessionId, 'waiting_approval');
    }
    #emitSessionState(sessionId, runState, failedRequestId) {
        if (this.#isSubagentSession(sessionId)) {
            return;
        }
        const header = this.#ctx.sessions.get(sessionId)?.header;
        const prev = this.#sessionMeta.get(sessionId);
        const title = prev?.title ?? optionalString(header?.title);
        const workspacePath = optionalString(header?.cwd) ?? prev?.workspacePath;
        const summary = prev?.summary;
        this.#sessionMeta.set(sessionId, {
            runState,
            ...(title !== undefined ? { title } : {}),
            ...(workspacePath !== undefined ? { workspacePath } : {}),
            ...(summary !== undefined ? { summary } : {}),
        });
        this.#wsClient.send({
            type: 'session_state_changed',
            ...(failedRequestId ? { failed_request_id: failedRequestId } : {}),
            peer_id: this.#peerId,
            session_id: sessionId,
            run_state: runState,
            ...(title !== undefined ? { title } : {}),
            ...(workspacePath !== undefined ? { workspace_path: workspacePath } : {}),
            ...(summary !== undefined ? { summary } : {}),
        });
    }
}
/**
 * Cordis plugin entry point.
 */
export function apply(ctx, config = {}, internals = {}) {
    const runtime = new FlockRuntime(ctx, config, internals);
    ctx.provide('flockBridge', runtime);
    ctx.effect(() => {
        const disposers = [];
        const safeRegister = (register, label) => {
            try {
                const detach = register();
                if (typeof detach === 'function') {
                    disposers.push(detach);
                }
            }
            catch (error) {
                internals.onLog?.(`failed to attach ${label} listener: ${describeError(error)}`);
            }
        };
        safeRegister(() => ctx.on('agent/assistant-stream', (payload) => {
            runtime.onAssistantFrame(payload);
        }, { global: true }), 'agent/assistant-stream');
        safeRegister(() => ctx.on('approval/request', runtime.approvalListener(), {
            global: true,
            prepend: true,
        }), 'approval/request');
        safeRegister(() => ctx.on('user-questions/request', runtime.questionListener(), {
            global: true,
            prepend: true,
        }), 'user-questions/request');
        safeRegister(() => ctx.on('session/created', (session) => {
            runtime.onSessionCreated(session);
        }, { global: true }), 'session/created');
        safeRegister(() => ctx.on('api-session/added', (summary) => {
            runtime.onSessionAdded(summary);
        }, { global: true }), 'api-session/added');
        safeRegister(() => ctx.on('api-session/removed', (sessionId) => {
            runtime.onSessionRemoved(sessionId);
        }, { global: true }), 'api-session/removed');
        safeRegister(() => ctx.on('workspace/session-archived', (payload) => {
            runtime.onSessionArchived(payload);
        }, { global: true }), 'workspace/session-archived');
        safeRegister(() => ctx.on('api-session/status', (sessionId, isRunning) => {
            runtime.onSessionStatus(sessionId, isRunning);
        }, { global: true }), 'api-session/status');
        safeRegister(() => ctx.on('api-session/error', (sessionId, err) => {
            runtime.onSessionError(sessionId, err);
        }, { global: true }), 'api-session/error');
        const detachTools = runtime.registerTools();
        runtime.start();
        return () => {
            try {
                for (const detach of disposers) {
                    try {
                        detach();
                    }
                    catch (error) {
                        internals.onLog?.(`listener teardown error: ${describeError(error)}`);
                    }
                }
                detachTools();
                runtime.stop();
            }
            catch (error) {
                internals.onLog?.(`teardown error: ${describeError(error)}`);
            }
        };
    });
}
//# sourceMappingURL=host.js.map