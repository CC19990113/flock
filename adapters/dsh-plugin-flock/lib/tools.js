/**
 * Native DSH tools registered into `ctx.tools` for Flock multi-agent communication
 * and unified MCP gateway access.
 *
 * Registers:
 * - `flock_roster`
 * - `flock_list_sessions`
 * - `flock_send` (extracts `from_session` from `exec.agent` so replies route back)
 * - `flock_wait_inbox`
 * - `flock_room_history`
 * - `flock_sessiongraph`
 * - `flock_memory`
 * - `flock_mcp_list`
 * - `flock_mcp_schema`
 * - `flock_mcp_call`
 * - `flock_goal`
 * - `flock_schedule`
 * - `flock_worktree`
 * - `flock_workspace`
 *
 * @module dsh-plugin-flock/tools
 */
import { sessionIdOf } from "./services.js";
import { resolveFlockAuthToken, resolveFlockHttpUrl } from "./ws-client.js";
const DEFAULT_HTTP_TIMEOUT_MS = 30_000;
function combineAbortSignals(callerSignal, timeoutMs) {
    const timeoutController = new AbortController();
    const timer = setTimeout(() => {
        timeoutController.abort(new Error(`Flock HTTP request timed out after ${timeoutMs}ms`));
    }, timeoutMs);
    timer.unref?.();
    if (callerSignal === undefined) {
        return {
            signal: timeoutController.signal,
            cleanup: () => clearTimeout(timer),
        };
    }
    if (typeof AbortSignal.any === 'function') {
        return {
            signal: AbortSignal.any([callerSignal, timeoutController.signal]),
            cleanup: () => clearTimeout(timer),
        };
    }
    const combined = new AbortController();
    const onCallerAbort = () => combined.abort(callerSignal.reason);
    const onTimeoutAbort = () => combined.abort(timeoutController.signal.reason);
    if (callerSignal.aborted) {
        combined.abort(callerSignal.reason);
    }
    else {
        callerSignal.addEventListener('abort', onCallerAbort, { once: true });
        timeoutController.signal.addEventListener('abort', onTimeoutAbort, { once: true });
    }
    return {
        signal: combined.signal,
        cleanup: () => {
            clearTimeout(timer);
            callerSignal.removeEventListener('abort', onCallerAbort);
            timeoutController.signal.removeEventListener('abort', onTimeoutAbort);
        },
    };
}
async function requestJson(fetchImpl, url, init, authTokenOverride, timeoutMs = DEFAULT_HTTP_TIMEOUT_MS) {
    const token = resolveFlockAuthToken(authTokenOverride);
    const headers = new Headers(init.headers);
    if (token !== undefined && !headers.has('authorization')) {
        headers.set('Authorization', `Bearer ${token}`);
    }
    const effectiveTimeoutMs = typeof timeoutMs === 'number' && Number.isFinite(timeoutMs) && timeoutMs > 0
        ? timeoutMs
        : DEFAULT_HTTP_TIMEOUT_MS;
    const { signal, cleanup } = combineAbortSignals(init.signal ?? undefined, effectiveTimeoutMs);
    let response;
    let text;
    let errorDetail;
    try {
        response = await fetchImpl(url, { ...init, headers, signal });
        if (response.ok)
            text = await response.text();
        else {
            if ([400, 403, 404, 409, 422].includes(response.status)) {
                const errorText = await response.text().catch(() => '');
                if (errorText) {
                    try {
                        const body = JSON.parse(errorText);
                        for (const key of ['error', 'message', 'detail']) {
                            if (typeof body[key] === 'string' && body[key].trim()) {
                                errorDetail = body[key].trim();
                                break;
                            }
                        }
                    }
                    catch {
                        // Keep the generic status error for non-JSON responses.
                    }
                    if (errorDetail === undefined &&
                        (response.status === 403 || response.status === 409) &&
                        errorText.trim().length <= 300 &&
                        !/<\s*\/?\s*html\b|<!doctype\b/i.test(errorText)) {
                        errorDetail = errorText.trim();
                    }
                }
            }
            else {
                await response.body?.cancel().catch(() => { });
            }
            text = '';
        }
    }
    catch {
        if (signal.aborted)
            throw signal.reason;
        throw new Error('Flock HTTP transport failed');
    }
    finally {
        cleanup();
    }
    if (!response.ok) {
        if (errorDetail !== undefined) {
            const forceHint = response.status === 409 &&
                /dirty|unmerged|uncommitted|untracked/i.test(errorDetail) &&
                !/force\s*[:=]/i.test(errorDetail)
                ? ' Pass force: true to discard the worktree changes.'
                : '';
            throw new Error(`Flock HTTP ${response.status}: ${errorDetail}${forceHint}`);
        }
        throw new Error(`Flock HTTP ${response.status}`);
    }
    if (!text)
        return null;
    try {
        return JSON.parse(text);
    }
    catch {
        throw new Error(`Flock HTTP ${response.status} returned malformed JSON`);
    }
}
function readRequiredString(value, field) {
    const trimmed = typeof value === 'string' ? value.trim() : '';
    if (!trimmed)
        throw new Error(`${field} must be a non-empty string`);
    return trimmed;
}
function readOptionalTrimmedString(value) {
    if (typeof value !== 'string')
        return undefined;
    const trimmed = value.trim();
    return trimmed.length > 0 ? trimmed : undefined;
}
function firstDefined(args, ...keys) {
    for (const key of keys) {
        if (args[key] !== undefined && args[key] !== null)
            return args[key];
    }
    return undefined;
}
function readAliasedOptionalString(args, ...keys) {
    return readOptionalTrimmedString(firstDefined(args, ...keys));
}
function appendQueryValue(params, key, value, options = {}) {
    if (typeof value === 'string') {
        const next = options.trimString === false ? value : value.trim();
        if (next)
            params.set(key, next);
        return;
    }
    if (typeof value === 'number' && Number.isFinite(value)) {
        params.set(key, options.integer === false ? String(value) : String(Math.floor(value)));
        return;
    }
    if (typeof value === 'boolean')
        params.set(key, String(value));
}
function withQuery(path, params) {
    const query = params.toString();
    return query ? `${path}?${query}` : path;
}
function normalizeTargets(raw) {
    if (!Array.isArray(raw) || raw.length === 0) {
        throw new Error('targets must be a non-empty array');
    }
    return raw.map((entry) => {
        if (typeof entry === 'string') {
            return { peer_id: entry, session_strategy: { kind: 'auto' } };
        }
        if (typeof entry !== 'object' || entry === null) {
            throw new Error('each target must be an object with peer_id');
        }
        const obj = entry;
        const peerId = typeof obj.peer_id === 'string' ? obj.peer_id.trim() : '';
        if (!peerId)
            throw new Error('target.peer_id must be a non-empty string');
        const strategy = obj.session_strategy;
        if (strategy === undefined || strategy === null || strategy === 'auto') {
            return { peer_id: peerId, session_strategy: { kind: 'auto' } };
        }
        if (typeof strategy === 'object') {
            const s = strategy;
            const rawKind = typeof s.kind === 'string'
                ? s.kind
                : typeof s.type === 'string'
                    ? s.type
                    : '';
            const kind = rawKind.toLowerCase();
            if (kind === 'new') {
                return {
                    peer_id: peerId,
                    session_strategy: {
                        kind: 'new',
                        ...(typeof s.title === 'string' ? { title: s.title } : {}),
                        ...(typeof s.cwd === 'string' ? { cwd: s.cwd } : {}),
                    },
                };
            }
            if (kind === 'existing' || typeof s.session_id === 'string') {
                const sid = typeof s.session_id === 'string' ? s.session_id : '';
                if (!sid)
                    throw new Error('session_strategy.existing requires session_id');
                return { peer_id: peerId, session_strategy: { kind: 'existing', session_id: sid } };
            }
        }
        return { peer_id: peerId, session_strategy: { kind: 'auto' } };
    });
}
const scheduleRoomModes = ['reuse_bound_room', 'new_room_per_run'];
function readScheduleObject(value, field) {
    if (typeof value !== 'object' || value === null || Array.isArray(value)) {
        throw new Error(`${field} must be an object`);
    }
    return value;
}
function readScheduleBoolean(value, field) {
    if (typeof value !== 'boolean')
        throw new Error(`${field} must be a boolean`);
    return value;
}
function normalizeScheduleTrigger(raw) {
    const trigger = readScheduleObject(raw, 'trigger');
    const kind = readRequiredString(trigger.kind, 'trigger.kind');
    if (kind === 'once') {
        const runAt = trigger.run_at_ms;
        if (typeof runAt !== 'number' || !Number.isSafeInteger(runAt)) {
            throw new Error('trigger.run_at_ms must be a safe integer');
        }
        return { kind, run_at_ms: runAt };
    }
    if (kind === 'interval') {
        const seconds = trigger.every_secs;
        if (typeof seconds !== 'number' || !Number.isSafeInteger(seconds) || seconds < 10) {
            throw new Error('trigger.every_secs must be a safe integer of at least 10');
        }
        return { kind, every_secs: seconds };
    }
    if (kind === 'cron') {
        const expr = readRequiredString(trigger.expr, 'trigger.expr');
        if (expr.split(/\s+/).length !== 5)
            throw new Error('trigger.expr must contain 5 cron fields');
        if (trigger.timezone === undefined)
            return { kind, expr };
        const timezone = trigger.timezone === null ? null : readRequiredString(trigger.timezone, 'trigger.timezone');
        return { kind, expr, timezone };
    }
    throw new Error('trigger.kind must be once, interval, or cron');
}
function normalizeScheduleStrategy(raw, field) {
    if (raw === undefined || raw === null || raw === 'auto')
        return { kind: 'auto' };
    const strategy = readScheduleObject(raw, field);
    const kind = readRequiredString(strategy.kind, `${field}.kind`);
    if (kind === 'auto')
        return { kind };
    if (kind === 'new') {
        const { title, cwd } = strategy;
        return {
            kind,
            ...(title !== undefined ? { title: readRequiredString(title, `${field}.title`) } : {}),
            ...(cwd !== undefined ? { cwd: readRequiredString(cwd, `${field}.cwd`) } : {}),
        };
    }
    if (kind === 'existing') {
        const session_id = readRequiredString(strategy.session_id, `${field}.session_id`);
        if (strategy.fallback_to_new === undefined)
            return { kind, session_id };
        return {
            kind,
            session_id,
            fallback_to_new: readScheduleBoolean(strategy.fallback_to_new, `${field}.fallback_to_new`),
        };
    }
    throw new Error(`${field}.kind must be auto, new, or existing`);
}
function normalizeScheduleTargets(raw) {
    if (!Array.isArray(raw) || raw.length === 0)
        throw new Error('targets must be a non-empty array');
    return raw.map((entry, index) => {
        const field = `targets[${index}]`;
        const target = typeof entry === 'string' ? { peer_id: entry } : readScheduleObject(entry, field);
        return {
            peer_id: readRequiredString(target.peer_id, `${field}.peer_id`),
            session_strategy: normalizeScheduleStrategy(target.session_strategy, `${field}.session_strategy`),
        };
    });
}
function schedulePayload(operation, args) {
    const payload = {};
    const creating = operation === 'create';
    for (const key of ['name', 'prompt']) {
        if (creating || args[key] !== undefined)
            payload[key] = readRequiredString(args[key], key);
    }
    if (creating || args.trigger !== undefined)
        payload.trigger = normalizeScheduleTrigger(args.trigger);
    if (creating || args.targets !== undefined)
        payload.targets = normalizeScheduleTargets(args.targets);
    if (args.enabled !== undefined)
        payload.enabled = readScheduleBoolean(args.enabled, 'enabled');
    if (args.room_mode !== undefined) {
        const mode = readRequiredString(args.room_mode, 'room_mode');
        if (!scheduleRoomModes.includes(mode)) {
            throw new Error('room_mode must be reuse_bound_room or new_room_per_run');
        }
        payload.room_mode = mode;
    }
    for (const key of ['room_id', 'default_cwd']) {
        if (args[key] !== undefined)
            payload[key] = readRequiredString(args[key], key);
        const clear = `clear_${key}`;
        if (!creating && args[clear] !== undefined) {
            payload[clear] = readScheduleBoolean(args[clear], clear);
            if (payload[clear] && args[key] !== undefined) {
                throw new Error(`cannot supply ${key} when ${clear} is true`);
            }
        }
    }
    if (!creating && Object.keys(payload).length === 0) {
        throw new Error('flock_schedule update requires at least one field to change');
    }
    return payload;
}
export function createFlockToolDefinitions(options = {}) {
    const httpUrl = resolveFlockHttpUrl(options.httpUrl);
    const peerId = options.peerId ?? 'dsh';
    const authTokenOverride = options.authToken;
    const requestTimeoutMs = options.requestTimeoutMs ?? DEFAULT_HTTP_TIMEOUT_MS;
    const fetchImpl = options.fetchImpl ?? globalThis.fetch;
    const fetchJson = (url, init, toolName) => {
        const headers = new Headers(init.headers);
        if (toolName) {
            headers.set('x-flock-tool', toolName);
            if (!headers.has('x-flock-peer')) {
                headers.set('x-flock-peer', peerId);
            }
        }
        return requestJson(fetchImpl, url, { ...init, headers }, authTokenOverride, requestTimeoutMs);
    };
    const rosterTool = {
        name: 'flock_roster',
        description: 'List all peer harnesses registered in Flock (antigravity, dsh, chatgpt, claude, grok, codebuddy_cn, zcode, qoder, kimi, and any custom peers), their online state, capabilities, permissions, and whether Flock global pause is active.',
        parameters: {
            type: 'object',
            properties: {},
            additionalProperties: false,
        },
        output: {
            schema: {
                type: 'object',
                additionalProperties: false,
                properties: {
                    global_paused: { type: 'boolean' },
                    peers: { type: 'array' },
                },
                required: ['global_paused', 'peers'],
            },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (_args, exec) => {
            const data = (await fetchJson(`${httpUrl}/api/v1/status`, {
                method: 'GET',
                signal: exec.signal,
            }, 'flock_roster'));
            const peers = Array.isArray(data?.peers) ? data.peers : [];
            const globalPaused = Boolean(data?.paused);
            return { global_paused: globalPaused, peers };
        },
    };
    const listSessionsTool = {
        name: 'flock_list_sessions',
        description: 'List live and recent historical sessions and workspaces for any Flock peer (antigravity, dsh, chatgpt, claude, grok, codebuddy_cn, zcode, qoder, kimi) to decide between Existing vs New session strategies, with optional workspace_path, query, run_state, and limit filters.',
        parameters: {
            type: 'object',
            properties: {
                peer_id: {
                    type: 'string',
                    description: 'Target peer identifier (e.g. "antigravity", "dsh", "chatgpt", "claude", "grok", "codebuddy_cn", "zcode", "qoder", or "kimi").',
                },
                workspace_path: {
                    type: 'string',
                    description: 'Optional case-insensitive workspace path substring filter.',
                },
                query: {
                    type: 'string',
                    description: 'Optional case-insensitive search across title, summary, session_id, and workspace_path.',
                },
                run_state: {
                    type: 'string',
                    description: 'Optional run_state filter (idle, busy, waiting_approval, offline).',
                },
                limit: {
                    type: 'number',
                    description: 'Optional maximum number of sessions to return (default 25, max 200).',
                },
            },
            required: ['peer_id'],
            additionalProperties: false,
        },
        output: {
            schema: {
                type: 'object',
                additionalProperties: false,
                properties: {
                    peer_id: { type: 'string' },
                    sessions: { type: 'array' },
                },
                required: ['peer_id', 'sessions'],
            },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const targetPeer = typeof args.peer_id === 'string' ? args.peer_id.trim() : '';
            if (!targetPeer)
                throw new Error('peer_id is required');
            const params = new URLSearchParams();
            if (typeof args.workspace_path === 'string' && args.workspace_path.trim()) {
                params.set('workspace_path', args.workspace_path.trim());
            }
            if (typeof args.query === 'string' && args.query.trim()) {
                params.set('query', args.query.trim());
            }
            if (typeof args.run_state === 'string' && args.run_state.trim()) {
                params.set('run_state', args.run_state.trim());
            }
            if (typeof args.limit === 'number' && Number.isFinite(args.limit) && args.limit > 0) {
                params.set('limit', String(Math.floor(args.limit)));
            }
            const qs = params.toString();
            const url = `${httpUrl}/api/v1/peers/${encodeURIComponent(targetPeer)}/sessions${qs ? `?${qs}` : ''}`;
            const data = await fetchJson(url, {
                method: 'GET',
                signal: exec.signal,
            }, 'flock_list_sessions');
            const sessions = Array.isArray(data)
                ? data
                : Array.isArray(data?.sessions)
                    ? data.sessions
                    : [];
            return { peer_id: targetPeer, sessions };
        },
    };
    const sendTool = {
        name: 'flock_send',
        description: 'Send a non-blocking message to one or more Flock peer targets (antigravity, dsh, chatgpt, claude, grok, codebuddy_cn, zcode, qoder, kimi, or "human" when replying directly in a Flock room) using Auto, Existing { session_id }, or New { title, cwd } session strategies. Automatically attaches this DSH session ID so replies route back to this window. Preserve reply_to within the same channel. For cross-channel help use parent_message_id with channel_id or channel_peers. Subagent sessions are isolated and excluded from Flock room streaming.',
        parameters: {
            type: 'object',
            properties: {
                targets: {
                    type: 'array',
                    description: 'Recipient target routes, e.g. [{ "peer_id": "antigravity", "session_strategy": { "kind": "existing", "session_id": "..." } }] or [{ "peer_id": "antigravity", "session_strategy": { "kind": "new", "cwd": "/path/to/repo" } }], or [{ "peer_id": "human" }] when replying to a human-initiated room.',
                    items: {
                        type: 'object',
                        properties: {
                            peer_id: { type: 'string' },
                            session_strategy: {
                                type: 'object',
                                description: 'Session routing strategy: { "kind": "auto" }, { "kind": "existing", "session_id": "<id>" }, or { "kind": "new", "title": "...", "cwd": "/abs/path" }.',
                            },
                        },
                        required: ['peer_id'],
                    },
                },
                content: {
                    type: 'string',
                    description: 'Message text to deliver to the target peer(s).',
                },
                room_id: {
                    type: 'string',
                    description: 'Optional room ID to post into; omit to let Flock resolve/create one.',
                },
                room_title: {
                    type: 'string',
                    description: 'Concise descriptive conversation title chosen by the AI (e.g. "Fix Flock topbar zoom"). Always provide when starting a new room or when the current room still has a placeholder title.',
                },
                reply_to: {
                    type: 'string',
                    description: 'Optional message ID this message replies to.',
                },
                channel_id: { type: 'string' },
                channel_peers: { type: 'array', items: { type: 'string' } },
                parent_message_id: { type: 'string' },
                purpose: { type: 'string', enum: ['message', 'question', 'progress', 'handoff', 'answer', 'final'] },
                round_topic: { type: 'string' },
                attachments: { type: 'array', items: { type: 'object' } },
            },
            required: ['targets', 'content'],
            additionalProperties: false,
        },
        output: {
            schema: {
                type: 'object',
                additionalProperties: false,
                properties: {
                    message_id: { type: 'string' },
                    room_id: { type: 'string' },
                    channel_id: { type: 'string' },
                    deliveries: { type: 'array' },
                },
                required: ['message_id', 'room_id', 'deliveries'],
            },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const content = typeof args.content === 'string' ? args.content : '';
            if (!content.trim())
                throw new Error('content must be a non-empty string');
            const targets = normalizeTargets(args.targets);
            const roomId = typeof args.room_id === 'string' && args.room_id.trim().length > 0
                ? args.room_id.trim()
                : undefined;
            const roomTitle = typeof args.room_title === 'string' && args.room_title.trim().length > 0
                ? args.room_title.trim()
                : undefined;
            const replyTo = typeof args.reply_to === 'string' && args.reply_to.trim().length > 0
                ? args.reply_to.trim()
                : undefined;
            const fromSession = sessionIdOf(exec.agent);
            const payload = {
                from_peer: peerId,
                ...(fromSession !== undefined ? { from_session: fromSession } : {}),
                ...(roomId !== undefined ? { room_id: roomId } : {}),
                ...(roomTitle !== undefined ? { room_title: roomTitle } : {}),
                targets,
                content,
                ...(replyTo !== undefined ? { reply_to: replyTo } : {}),
                channel_id: readOptionalTrimmedString(args.channel_id),
                channel_peers: args.channel_peers,
                parent_message_id: readOptionalTrimmedString(args.parent_message_id),
                purpose: readOptionalTrimmedString(args.purpose),
                round_topic: readOptionalTrimmedString(args.round_topic),
                attachments: args.attachments,
            };
            const targetUrl = roomId !== undefined
                ? `${httpUrl}/api/v1/rooms/${encodeURIComponent(roomId)}/messages`
                : `${httpUrl}/api/v1/messages`;
            const res = (await fetchJson(targetUrl, {
                method: 'POST',
                headers: { 'content-type': 'application/json' },
                body: JSON.stringify(payload),
                signal: exec.signal,
            }, 'flock_send'));
            const messageId = typeof res?.message_id === 'string' ? res.message_id : '';
            const resolvedRoomId = typeof res?.room_id === 'string' ? res.room_id : (roomId ?? '');
            if (resolvedRoomId) {
                options.onFlockSendSuccess?.({
                    sessionId: fromSession,
                    roomId: resolvedRoomId,
                    messageId,
                });
            }
            return {
                message_id: messageId,
                room_id: resolvedRoomId,
                ...(typeof res?.channel_id === 'string' ? { channel_id: res.channel_id } : {}),
                deliveries: Array.isArray(res?.deliveries) ? res.deliveries : [],
            };
        },
    };
    const waitInboxTool = {
        name: 'flock_wait_inbox',
        description: 'Long-poll wait for replies, room updates, or Goal DAG progress (via goal_id or room_id + optional after_message_id), returning immediately when newer messages arrive or waiting up to timeout_secs (default 55s, max 1800s) with status_snapshot on timeout.',
        parameters: {
            type: 'object',
            properties: {
                room_id: {
                    type: 'string',
                    description: 'Optional Flock room ID to long-poll for new messages or replies.',
                },
                channel_id: { type: 'string' },
                goal_id: {
                    type: 'string',
                    description: 'Optional Goal ID to long-poll for Goal task progress, attention requests, or completion.',
                },
                after_message_id: {
                    type: 'string',
                    description: 'Optional message_id watermark from your previous flock_send, flock_goal(create).wait_cursor, or flock_wait_inbox call; only messages strictly after this ID are returned.',
                },
                peer_id: {
                    type: 'string',
                    description: 'Optional local peer filter to exclude your own messages (defaults to the configured peer).',
                },
                timeout_secs: {
                    type: 'number',
                    description: 'Maximum seconds to wait for new messages (default 55, max 1800).',
                },
            },
            additionalProperties: false,
        },
        output: {
            schema: {
                type: 'object',
                additionalProperties: true,
            },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const roomId = readOptionalTrimmedString(args.room_id);
            const goalId = readOptionalTrimmedString(args.goal_id);
            if (!roomId && !goalId) {
                throw new Error('flock_wait_inbox requires either room_id or goal_id');
            }
            const afterMessageId = readOptionalTrimmedString(args.after_message_id);
            const excludePeer = readOptionalTrimmedString(args.peer_id) ?? peerId;
            const sessionId = readOptionalTrimmedString(sessionIdOf(exec.agent));
            const rawTimeout = typeof args.timeout_secs === 'number' && Number.isFinite(args.timeout_secs)
                ? Math.floor(args.timeout_secs)
                : 55;
            const timeoutSecs = Math.max(1, Math.min(1800, rawTimeout));
            const params = new URLSearchParams();
            const channelId = readOptionalTrimmedString(args.channel_id);
            if (channelId && !goalId)
                params.set('channel_id', channelId);
            if (afterMessageId !== undefined)
                params.set('after_message_id', afterMessageId);
            if (excludePeer !== '')
                params.set('exclude_peer', excludePeer);
            if (sessionId && excludePeer === peerId)
                params.set('session_id', sessionId);
            params.set('timeout_secs', String(timeoutSecs));
            const httpTimeoutMs = Math.max(requestTimeoutMs, timeoutSecs * 1000 + 5_000);
            const endpoint = goalId
                ? `${httpUrl}/api/v1/goals/${encodeURIComponent(goalId)}/wait?${params.toString()}`
                : `${httpUrl}/api/v1/rooms/${encodeURIComponent(roomId)}/wait?${params.toString()}`;
            return await requestJson(fetchImpl, endpoint, {
                method: 'GET',
                headers: {
                    'x-flock-tool': 'flock_wait_inbox',
                    'x-flock-peer': peerId,
                },
                signal: exec.signal,
            }, authTokenOverride, httpTimeoutMs);
        },
    };
    const roomHistoryTool = {
        name: 'flock_room_history',
        description: 'Read recent message history from a Flock room.',
        parameters: {
            type: 'object',
            properties: {
                room_id: {
                    type: 'string',
                    description: 'Room ID to read messages from.',
                },
                channel_id: { type: 'string' },
                limit: {
                    type: 'number',
                    description: 'Optional maximum number of recent messages to return.',
                },
            },
            required: ['room_id'],
            additionalProperties: false,
        },
        output: {
            schema: {
                type: 'object',
                additionalProperties: false,
                properties: {
                    room_id: { type: 'string' },
                    room: { type: 'object' },
                    messages: { type: 'array' },
                },
                required: ['room_id', 'messages'],
            },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const roomId = typeof args.room_id === 'string' ? args.room_id.trim() : '';
            if (!roomId)
                throw new Error('room_id is required');
            const limit = typeof args.limit === 'number' && Number.isFinite(args.limit) && args.limit > 0
                ? Math.floor(args.limit)
                : undefined;
            const params = new URLSearchParams();
            if (limit)
                params.set('limit', String(limit));
            const channelId = readOptionalTrimmedString(args.channel_id);
            if (channelId)
                params.set('channel_id', channelId);
            const query = params.size ? '?' + params.toString() : '';
            const data = await fetchJson(`${httpUrl}/api/v1/rooms/${encodeURIComponent(roomId)}/messages${query}`, {
                method: 'GET',
                signal: exec.signal,
            }, 'flock_room_history');
            const record = typeof data === 'object' && data !== null && !Array.isArray(data)
                ? data
                : null;
            const messages = Array.isArray(data)
                ? data
                : Array.isArray(record?.messages)
                    ? record.messages
                    : [];
            const room = typeof record?.room === 'object' && record.room !== null ? record.room : undefined;
            return {
                room_id: roomId,
                ...(room !== undefined ? { room } : {}),
                messages,
            };
        },
    };
    const sessionGraphTool = {
        name: 'flock_sessiongraph',
        description: 'Query or index session history across local and remote Flock nodes (dsh, antigravity, chatgpt, claude, grok, codebuddy, zcode, qoder, kimi, flock_rooms). ' +
            'The 10 operations are search, recall, session, event, trace, timeline, workspaces, status, touched and index. ' +
            'Start with recall (BM25 + vector search) for compact cards. For session, pass sessionId as session_id and startSeq/endSeq as start_seq/end_seq, or center on around_seq. ' +
            'Use fold_tools=true (default) and max_chars to bound context. For full tool logs, use event with seq=eventSeq.',
        parameters: {
            type: 'object',
            properties: {
                operation: {
                    type: 'string',
                    enum: [
                        'search',
                        'recall',
                        'session',
                        'event',
                        'trace',
                        'timeline',
                        'workspaces',
                        'status',
                        'touched',
                        'index',
                    ],
                    description: 'Choose search (default), recall, session, event, trace, timeline, workspaces, status, touched or index. Search with mode="cards" runs recall.',
                },
                mode: {
                    type: 'string',
                    description: 'Set to "cards" for compact recall cards. Omit for standard search hits.',
                },
                query: {
                    type: 'string',
                    description: 'Query text for search or recall, or a path filter for touched.',
                },
                session_id: {
                    type: 'string',
                    description: 'Session ID or unique prefix required for session, event or trace. Also filters search, recall, touched and index.',
                },
                around_seq: {
                    type: 'integer',
                    description: 'Center a session window on this entry sequence number.',
                },
                start_seq: {
                    type: 'integer',
                    description: 'Inclusive lower sequence bound for session entries.',
                },
                end_seq: {
                    type: 'integer',
                    description: 'Inclusive upper sequence bound for session entries.',
                },
                before_seq: {
                    type: 'integer',
                    description: 'Read session entries strictly before this sequence. Use the first returned seq to page backwards. Overrides around_seq.',
                },
                window_turns: {
                    type: 'integer',
                    minimum: 0,
                    description: 'Turns on each side of around_seq for session (default 4, capped at 20).',
                },
                fold_tools: {
                    type: 'boolean',
                    description: 'Fold large tool calls and results in session entries (default true).',
                },
                max_chars: {
                    type: 'integer',
                    minimum: 0,
                    description: 'Character budget for session entries (default 10000, 0 disables the cap).',
                },
                workspace: {
                    type: 'string',
                    description: 'A trailing slash selects a path prefix for search, recall, timeline and touched. For index it selects an exact path. ' +
                        'The workspaces operation matches partial paths and registered names, including workspaces without sessions.',
                },
                source: {
                    type: 'string',
                    enum: [
                        'dsh',
                        'antigravity',
                        'chatgpt',
                        'claude',
                        'grok',
                        'codebuddy',
                        'zcode',
                        'qoder',
                        'kimi',
                        'flock_rooms',
                    ],
                    description: 'Filter by source harness: dsh, antigravity, chatgpt, claude, grok, codebuddy, zcode, qoder, kimi, or flock_rooms.',
                },
                since: {
                    type: 'integer',
                    description: 'Inclusive lower timestamp bound in Unix milliseconds.',
                },
                until: {
                    type: 'integer',
                    description: 'Inclusive upper timestamp bound in Unix milliseconds.',
                },
                kinds: {
                    type: 'array',
                    items: {
                        type: 'string',
                        enum: ['user', 'assistant', 'tool', 'tool_result', 'title', 'session_link'],
                    },
                    description: 'Filter search or recall by user, assistant, tool, tool_result, title or session_link. An empty array matches nothing.',
                },
                has_errors: {
                    type: 'boolean',
                    description: 'Filter recall digests by presence or absence of errors. For search, true requires error signals in the entry text.',
                },
                file: {
                    type: 'string',
                    description: 'Match a file path or basename in recall files or search text. Also filters touched when query is omitted.',
                },
                limit: {
                    type: 'integer',
                    minimum: 0,
                    description: 'Defaults to 5 for recall, 20 for search/timeline/workspaces (25 across nodes), 50 for touched or session, and 500 for session windows or ranges without before_seq. ' +
                        'Recall and merged pages are capped at 200.',
                },
                offset: {
                    type: 'integer',
                    minimum: 0,
                    description: 'Pagination offset (default 0, ignored for session with before_seq).',
                },
                dedupe_by_session: {
                    type: 'boolean',
                    description: 'Keep only the best hit per session for search or recall (default true).',
                },
                seq: {
                    type: 'integer',
                    description: 'Event sequence number (required for event, optional for trace).',
                },
                window_before: {
                    type: 'integer',
                    minimum: 0,
                    description: 'Context entries before seq for event (default 0).',
                },
                window_after: {
                    type: 'integer',
                    minimum: 0,
                    description: 'Context entries after seq for event (default 0).',
                },
                depth: {
                    type: 'integer',
                    minimum: 0,
                    description: 'Descendant depth for trace without seq (default and maximum 64).',
                },
                max_snippet_chars: {
                    type: 'integer',
                    minimum: 0,
                    description: 'Search snippet limit (default 240 UTF-16 units) or recall digest limit (default 160 characters).',
                },
                force: {
                    type: 'boolean',
                    description: 'Force a full rebuild for index (default false).',
                },
                node: {
                    type: 'string',
                    description: 'Use "local", "all", or a remote hub ID, node ID, peer prefix or display name. ' +
                        'By default, search, recall, timeline, workspaces, status and touched without session_id query local and online remote nodes. ' +
                        'For session, event, trace and touched with session_id, the hub tries remote nodes only on a local NotFound result. Index defaults to local.',
                },
            },
            additionalProperties: false,
        },
        output: {
            schema: {
                type: 'object',
                additionalProperties: true,
            },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const payload = {};
            for (const key of [
                'operation',
                'mode',
                'query',
                'session_id',
                'around_seq',
                'start_seq',
                'end_seq',
                'before_seq',
                'window_turns',
                'fold_tools',
                'max_chars',
                'workspace',
                'source',
                'since',
                'until',
                'kinds',
                'has_errors',
                'file',
                'limit',
                'offset',
                'dedupe_by_session',
                'seq',
                'window_before',
                'window_after',
                'depth',
                'max_snippet_chars',
                'force',
                'node',
            ]) {
                if (args[key] !== undefined) {
                    payload[key] = args[key];
                }
            }
            return await fetchJson(`${httpUrl}/api/v1/sessiongraph/query`, {
                method: 'POST',
                headers: { 'content-type': 'application/json' },
                body: JSON.stringify(payload),
                signal: exec.signal,
            }, 'flock_sessiongraph');
        },
    };
    const memoryTool = {
        name: 'flock_memory',
        description: 'Progressive SessionGraph retrieval and local Markdown Vault access. Actions index, timeline, details, evidence, context, vault_list, vault_save, vault_delete, vault_consolidate, and vault_maintain use the Hub REST routes directly. Convenience aliases vault_read/get, vault_write, vault_edit, and vault_move map to the corresponding Vault GET or POST route.',
        parameters: {
            type: 'object',
            properties: {
                action: {
                    type: 'string',
                    enum: [
                        'index',
                        'timeline',
                        'details',
                        'evidence',
                        'context',
                        'vault_list',
                        'vault_save',
                        'vault_delete',
                        'vault_consolidate',
                        'vault_maintain',
                        'vault_read',
                        'vault_get',
                        'vault_write',
                        'vault_edit',
                        'vault_move',
                    ],
                    description: 'SessionGraph action or Vault action. index defaults to compact recall cards. vault_read/get read the Vault, and vault_write/edit/move save through the Vault upsert route.',
                },
                query: { type: 'string' },
                mode: { type: 'string', enum: ['cards', 'search', 'vault', 'combined'],
                    description: 'vault searches published local notes. combined also returns separate history cards for an exact absolute workspace.' },
                adaptive: { type: 'boolean', description: 'Enable adaptive ranking for startup context.' },
                session_id: { type: 'string' },
                sessionId: { type: 'string' },
                seq: { type: 'integer' },
                around_seq: { type: 'integer' },
                aroundSeq: { type: 'integer' },
                start_seq: { type: 'integer' },
                startSeq: { type: 'integer' },
                end_seq: { type: 'integer' },
                endSeq: { type: 'integer' },
                before_seq: { type: 'integer' },
                beforeSeq: { type: 'integer' },
                since: { type: 'integer' },
                after: { type: 'integer' },
                until: { type: 'integer' },
                before: { type: 'integer' },
                window_before: { type: 'integer' },
                windowBefore: { type: 'integer' },
                window_after: { type: 'integer' },
                windowAfter: { type: 'integer' },
                window_turns: { type: 'integer' },
                windowTurns: { type: 'integer' },
                max_chars: { type: 'integer' },
                maxChars: { type: 'integer' },
                max_snippet_chars: { type: 'integer' },
                maxSnippetChars: { type: 'integer' },
                fold_tools: { type: 'boolean' },
                foldTools: { type: 'boolean' },
                limit: { type: 'integer' },
                offset: { type: 'integer' },
                depth: { type: 'integer' },
                workspace: { type: 'string' },
                source: { type: 'string' },
                sources: { type: 'array', items: { type: 'string' } },
                node: { type: 'string' },
                kinds: { type: 'array', items: { type: 'string' } },
                dedupe_by_session: { type: 'boolean' },
                dedupeBySession: { type: 'boolean' },
                has_errors: { type: 'boolean' },
                hasErrors: { type: 'boolean' },
                file: { type: 'string' },
                force: { type: 'boolean' },
                scope: { type: 'string', enum: ['global', 'workspace', 'agent', 'shared'] },
                type: { type: 'string', enum: ['user', 'feedback', 'project', 'reference'] },
                kind: { type: 'string', enum: ['user', 'feedback', 'project', 'reference'] },
                agent: { type: 'string' },
                id: { type: 'string' },
                title: { type: 'string' },
                content: { type: 'string' },
                body: { type: 'string' },
                tags: { type: 'array', items: { type: 'string' } },
                draft: { type: 'boolean' },
                isDraft: { type: 'boolean' },
                is_draft: { type: 'boolean' },
                if_match: { type: 'string' },
                ifMatch: { type: 'string' },
                'If-Match': { type: 'string' },
                stale_only: { type: 'boolean' },
                staleOnly: { type: 'boolean' },
                staleness_days: { type: 'integer' },
                stalenessDays: { type: 'integer' },
                dry_run: { type: 'boolean' },
                dryRun: { type: 'boolean' },
                prune_stale: { type: 'boolean' },
                pruneStale: { type: 'boolean' },
                prune_stale_drafts: { type: 'boolean' },
                pruneStaleDrafts: { type: 'boolean' },
                maintenance_action: {
                    type: 'string',
                    description: 'Maintenance action: quick_check | vacuum | prune | prune_drafts.',
                },
                maintenanceAction: {
                    type: 'string',
                    description: 'Maintenance action: quick_check | vacuum | prune | prune_drafts.',
                },
                days: { type: 'integer' },
                max_mb: { type: 'integer' },
                maxMb: { type: 'integer' },
                maxMB: { type: 'integer' },
                max_tokens: { type: 'integer' },
                maxTokens: { type: 'integer' },
            },
            required: ['action'],
            additionalProperties: false,
        },
        output: {
            schema: { type: 'object', additionalProperties: true },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const action = readRequiredString(args.action, 'action').toLowerCase();
            const pick = (...keys) => firstDefined(args, ...keys);
            const copy = (payload, key, ...keys) => {
                const value = pick(...keys);
                if (value !== undefined && value !== null)
                    payload[key] = value;
            };
            const graphAction = action === 'index' || action === 'timeline' || action === 'details' || action === 'evidence';
            if (graphAction) {
                let operation;
                if (action === 'index') {
                    const mode = readAliasedOptionalString(args, 'mode') ?? 'cards';
                    if (mode === 'vault' || mode === 'combined') {
                        if ((args.node != null && args.node !== 'local') || Object.keys(args).some((key) => !['action', 'mode', 'node', 'query', 'workspace', 'agent', 'limit'].includes(key))) {
                            throw new Error('local note search accepts query, workspace, agent and limit');
                        }
                        const params = new URLSearchParams();
                        params.set('query', readRequiredString(args.query, 'query'));
                        for (const key of ['workspace', 'agent', 'limit'])
                            appendQueryValue(params, key, pick(key));
                        if (mode === 'combined')
                            params.set('history', 'true');
                        return await fetchJson(withQuery(`${httpUrl}/api/v1/sessiongraph/vault-search`, params), { method: 'GET', signal: exec.signal }, 'flock_memory');
                    }
                    if (mode !== 'cards' && mode !== 'search') {
                        throw new Error('index mode must be cards, search, vault or combined');
                    }
                    operation = mode === 'cards' ? 'recall' : 'search';
                }
                else {
                    operation = action === 'timeline' ? 'timeline' : action === 'details' ? 'session' : 'event';
                }
                const payload = { operation };
                copy(payload, 'query', 'query');
                copy(payload, 'session_id', 'session_id', 'sessionId');
                copy(payload, 'seq', 'seq');
                copy(payload, 'around_seq', 'around_seq', 'aroundSeq');
                copy(payload, 'start_seq', 'start_seq', 'startSeq');
                copy(payload, 'end_seq', 'end_seq', 'endSeq');
                copy(payload, 'before_seq', 'before_seq', 'beforeSeq');
                copy(payload, 'since', 'since', 'after');
                copy(payload, 'until', 'until', 'before');
                copy(payload, 'window_before', 'window_before', 'windowBefore');
                copy(payload, 'window_after', 'window_after', 'windowAfter');
                copy(payload, 'window_turns', 'window_turns', 'windowTurns');
                copy(payload, 'max_chars', 'max_chars', 'maxChars');
                copy(payload, 'max_snippet_chars', 'max_snippet_chars', 'maxSnippetChars');
                copy(payload, 'fold_tools', 'fold_tools', 'foldTools');
                copy(payload, 'limit', 'limit');
                copy(payload, 'offset', 'offset');
                copy(payload, 'depth', 'depth');
                copy(payload, 'workspace', 'workspace');
                copy(payload, 'source', 'source');
                copy(payload, 'sources', 'sources');
                copy(payload, 'node', 'node');
                copy(payload, 'kinds', 'kinds');
                copy(payload, 'dedupe_by_session', 'dedupe_by_session', 'dedupeBySession');
                copy(payload, 'has_errors', 'has_errors', 'hasErrors');
                copy(payload, 'file', 'file');
                copy(payload, 'force', 'force');
                if (action === 'details') {
                    if (payload.around_seq === undefined && payload.seq !== undefined) {
                        payload.around_seq = payload.seq;
                    }
                    if (payload.fold_tools === undefined)
                        payload.fold_tools = true;
                    if (payload.max_chars === undefined)
                        payload.max_chars = 10_000;
                }
                return await fetchJson(`${httpUrl}/api/v1/sessiongraph/query`, {
                    method: 'POST',
                    headers: { 'content-type': 'application/json' },
                    body: JSON.stringify(payload),
                    signal: exec.signal,
                }, 'flock_memory');
            }
            const vaultRead = action === 'context' || action === 'vault_list' || action === 'vault_read' || action === 'vault_get';
            if (vaultRead) {
                if (action === 'context') {
                    const params = new URLSearchParams();
                    appendQueryValue(params, 'workspace', pick('workspace'));
                    appendQueryValue(params, 'agent', pick('agent'));
                    appendQueryValue(params, 'query', pick('query'));
                    appendQueryValue(params, 'limit', pick('limit'));
                    appendQueryValue(params, 'adaptive', pick('adaptive'));
                    appendQueryValue(params, 'max_tokens', pick('max_tokens', 'maxTokens'));
                    return await fetchJson(withQuery(`${httpUrl}/api/v1/sessiongraph/context`, params), { method: 'GET', signal: exec.signal }, 'flock_memory');
                }
                const params = new URLSearchParams();
                appendQueryValue(params, 'id', pick('id'));
                appendQueryValue(params, 'offset', pick('offset'));
                appendQueryValue(params, 'scope', pick('scope'));
                appendQueryValue(params, 'type', pick('type', 'kind'));
                appendQueryValue(params, 'workspace', pick('workspace'));
                appendQueryValue(params, 'agent', pick('agent'));
                appendQueryValue(params, 'query', pick('query'));
                appendQueryValue(params, 'stale_only', pick('stale_only', 'staleOnly'));
                appendQueryValue(params, 'staleness_days', pick('staleness_days', 'stalenessDays'));
                appendQueryValue(params, 'limit', pick('limit'));
                return await fetchJson(withQuery(`${httpUrl}/api/v1/sessiongraph/vault`, params), { method: 'GET', signal: exec.signal }, 'flock_memory');
            }
            const ifMatch = readAliasedOptionalString(args, 'if_match', 'ifMatch', 'If-Match');
            const conditionalHeaders = () => ({
                ...(ifMatch !== undefined ? { 'If-Match': ifMatch } : {}),
            });
            if (action === 'vault_save' || action === 'vault_write' || action === 'vault_edit' || action === 'vault_move') {
                const id = readAliasedOptionalString(args, 'id');
                if ((action === 'vault_edit' || action === 'vault_move') && id === undefined) {
                    throw new Error(`${action} requires id`);
                }
                const kind = readAliasedOptionalString(args, 'type', 'kind');
                if (kind === undefined)
                    throw new Error(`${action} requires type`);
                const content = pick('content', 'body');
                if (typeof content !== 'string' || !content.trim()) {
                    throw new Error(`${action} requires non-empty content`);
                }
                const payload = {
                    scope: readAliasedOptionalString(args, 'scope') ?? 'global',
                    type: kind,
                    content,
                };
                copy(payload, 'id', 'id');
                copy(payload, 'title', 'title');
                copy(payload, 'workspace', 'workspace');
                copy(payload, 'agent', 'agent');
                copy(payload, 'tags', 'tags');
                copy(payload, 'draft', 'draft', 'isDraft', 'is_draft');
                copy(payload, 'staleness_days', 'staleness_days', 'stalenessDays');
                return await fetchJson(`${httpUrl}/api/v1/sessiongraph/vault`, {
                    method: 'POST',
                    headers: { 'content-type': 'application/json', ...conditionalHeaders() },
                    body: JSON.stringify(payload),
                    signal: exec.signal,
                }, 'flock_memory');
            }
            if (action === 'vault_delete') {
                const id = readRequiredString(args.id, 'id');
                const params = new URLSearchParams();
                appendQueryValue(params, 'scope', pick('scope'));
                appendQueryValue(params, 'workspace', pick('workspace'));
                appendQueryValue(params, 'agent', pick('agent'));
                return await fetchJson(withQuery(`${httpUrl}/api/v1/sessiongraph/vault/${encodeURIComponent(id)}`, params), {
                    method: 'DELETE',
                    headers: conditionalHeaders(),
                    signal: exec.signal,
                }, 'flock_memory');
            }
            if (action === 'vault_consolidate') {
                const payload = {};
                copy(payload, 'scope', 'scope');
                copy(payload, 'type', 'type', 'kind');
                copy(payload, 'workspace', 'workspace');
                copy(payload, 'agent', 'agent');
                copy(payload, 'query', 'query');
                copy(payload, 'id', 'id');
                copy(payload, 'stale_only', 'stale_only', 'staleOnly');
                copy(payload, 'staleness_days', 'staleness_days', 'stalenessDays');
                copy(payload, 'dry_run', 'dry_run', 'dryRun');
                copy(payload, 'prune_stale', 'prune_stale', 'pruneStale', 'prune_stale_drafts', 'pruneStaleDrafts');
                return await fetchJson(`${httpUrl}/api/v1/sessiongraph/vault/consolidate`, {
                    method: 'POST',
                    headers: { 'content-type': 'application/json', ...conditionalHeaders() },
                    body: JSON.stringify(payload),
                    signal: exec.signal,
                }, 'flock_memory');
            }
            if (action === 'vault_maintain') {
                const maintenanceAction = readAliasedOptionalString(args, 'maintenance_action', 'maintenanceAction');
                if (maintenanceAction === undefined) {
                    throw new Error('vault_maintain requires maintenance_action');
                }
                const payload = { action: maintenanceAction };
                copy(payload, 'days', 'days');
                copy(payload, 'max_mb', 'max_mb', 'maxMb', 'maxMB');
                copy(payload, 'dry_run', 'dry_run', 'dryRun');
                return await fetchJson(`${httpUrl}/api/v1/sessiongraph/maintenance`, {
                    method: 'POST',
                    headers: { 'content-type': 'application/json' },
                    body: JSON.stringify(payload),
                    signal: exec.signal,
                }, 'flock_memory');
            }
            throw new Error(`unsupported flock_memory action '${action}'`);
        },
    };
    const worktreeTool = {
        name: 'flock_worktree',
        description: 'Manage local Git worktrees with operation create, list, status, merge, remove, or gc. Remove preserves backend dirty and unmerged conflict messages and accepts force=true to discard changes.',
        parameters: {
            type: 'object',
            properties: {
                operation: {
                    type: 'string',
                    enum: ['create', 'list', 'status', 'merge', 'remove', 'gc'],
                },
                id: { type: 'string' },
                repo_root: { type: 'string' },
                name: { type: 'string' },
                branch: { type: 'string' },
                base_ref: { type: 'string' },
                into_branch: { type: 'string' },
                path: { type: 'string' },
                sparse_paths: { type: 'array', items: { type: 'string' } },
                artifact_mode: { type: 'string', enum: ['cow', 'symlink', 'shared', 'skip'] },
                no_artifacts: { type: 'boolean' },
                ttl_secs: { type: 'integer' },
                room_id: { type: 'string' },
                goal_id: { type: 'string' },
                session_id: { type: 'string' },
                ff_only: { type: 'boolean' },
                force: { type: 'boolean' },
                keep_branch: { type: 'boolean' },
                dry_run: { type: 'boolean' },
                merged_only: { type: 'boolean' },
            },
            required: ['operation'],
            additionalProperties: false,
        },
        output: {
            schema: { type: 'object', additionalProperties: true },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const operation = readRequiredString(args.operation, 'operation').toLowerCase();
            const pick = (...keys) => firstDefined(args, ...keys);
            const copy = (payload, key, ...keys) => {
                const value = pick(...keys);
                if (value !== undefined && value !== null)
                    payload[key] = value;
            };
            const query = (...entries) => {
                const params = new URLSearchParams();
                for (const [key, value] of entries)
                    appendQueryValue(params, key, value);
                return params;
            };
            if (operation === 'create') {
                const repoRoot = readRequiredString(args.repo_root, 'repo_root');
                const name = readRequiredString(args.name, 'name');
                const payload = { repo_root: repoRoot, name };
                copy(payload, 'branch', 'branch');
                copy(payload, 'base_ref', 'base_ref');
                copy(payload, 'path', 'path');
                copy(payload, 'sparse_paths', 'sparse_paths');
                const artifactMode = readAliasedOptionalString(args, 'artifact_mode');
                if (artifactMode !== undefined) {
                    if (!['cow', 'symlink', 'shared', 'skip'].includes(artifactMode)) {
                        throw new Error('artifact_mode must be cow, symlink, shared, or skip');
                    }
                    payload.artifact_mode = artifactMode;
                }
                copy(payload, 'no_artifacts', 'no_artifacts');
                copy(payload, 'ttl_secs', 'ttl_secs');
                copy(payload, 'room_id', 'room_id');
                copy(payload, 'goal_id', 'goal_id');
                copy(payload, 'session_id', 'session_id');
                return await fetchJson(`${httpUrl}/api/v1/worktrees`, {
                    method: 'POST',
                    headers: { 'content-type': 'application/json' },
                    body: JSON.stringify(payload),
                    signal: exec.signal,
                }, 'flock_worktree');
            }
            if (operation === 'list') {
                return await fetchJson(withQuery(`${httpUrl}/api/v1/worktrees`, query(['repo_root', pick('repo_root')], ['room_id', pick('room_id')], ['goal_id', pick('goal_id')])), { method: 'GET', signal: exec.signal }, 'flock_worktree');
            }
            if (operation === 'status') {
                const id = readRequiredString(args.id, 'id');
                return await fetchJson(withQuery(`${httpUrl}/api/v1/worktrees/${encodeURIComponent(id)}`, query(['repo_root', pick('repo_root')])), { method: 'GET', signal: exec.signal }, 'flock_worktree');
            }
            if (operation === 'merge') {
                const id = readRequiredString(args.id, 'id');
                const payload = { ff_only: pick('ff_only') ?? false };
                copy(payload, 'into_branch', 'into_branch');
                return await fetchJson(withQuery(`${httpUrl}/api/v1/worktrees/${encodeURIComponent(id)}/merge`, query(['repo_root', pick('repo_root')])), {
                    method: 'POST',
                    headers: { 'content-type': 'application/json' },
                    body: JSON.stringify(payload),
                    signal: exec.signal,
                }, 'flock_worktree');
            }
            if (operation === 'remove') {
                const id = readRequiredString(args.id, 'id');
                return await fetchJson(withQuery(`${httpUrl}/api/v1/worktrees/${encodeURIComponent(id)}`, query(['repo_root', pick('repo_root')], ['force', pick('force')], ['keep_branch', pick('keep_branch')])), { method: 'DELETE', signal: exec.signal }, 'flock_worktree');
            }
            if (operation === 'gc') {
                const payload = {
                    dry_run: pick('dry_run') ?? false,
                    merged_only: pick('merged_only') ?? false,
                };
                copy(payload, 'repo_root', 'repo_root');
                copy(payload, 'ttl_secs', 'ttl_secs');
                return await fetchJson(`${httpUrl}/api/v1/worktrees/gc`, {
                    method: 'POST',
                    headers: { 'content-type': 'application/json' },
                    body: JSON.stringify(payload),
                    signal: exec.signal,
                }, 'flock_worktree');
            }
            throw new Error(`unsupported flock_worktree operation '${operation}'`);
        },
    };
    const postMcpGateway = (path, payload, toolName, signal) => fetchJson(`${httpUrl}${path}`, {
        method: 'POST',
        headers: {
            'content-type': 'application/json',
            'X-Flock-Peer': peerId,
        },
        body: JSON.stringify(payload),
        signal,
    }, toolName);
    const mcpListTool = {
        name: 'flock_mcp_list',
        description: "List Flock-managed MCP servers and cached tool names/descriptions exposed to this DSH peer through Flock's unified MCP gateway.",
        parameters: {
            type: 'object',
            properties: {
                server: {
                    type: 'string',
                    description: 'Optional managed MCP server ID to filter or inspect.',
                },
                query: {
                    type: 'string',
                    description: 'Optional keyword filter matched against server ID, tool name, and description.',
                },
            },
            additionalProperties: false,
        },
        output: {
            schema: {
                type: 'object',
                additionalProperties: true,
            },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const server = readOptionalTrimmedString(args.server);
            const query = readOptionalTrimmedString(args.query);
            const payload = {
                ...(server !== undefined ? { server } : {}),
                ...(query !== undefined ? { query } : {}),
            };
            return await postMcpGateway('/api/v1/mcp/tools/list', payload, 'flock_mcp_list', exec.signal);
        },
    };
    const mcpSchemaTool = {
        name: 'flock_mcp_schema',
        description: 'Fetch the full inputSchema and description for a specific tool on a Flock-managed MCP server.',
        parameters: {
            type: 'object',
            properties: {
                server: {
                    type: 'string',
                    description: 'Managed MCP server ID (from flock_mcp_list).',
                },
                tool: {
                    type: 'string',
                    description: 'Tool name on that MCP server.',
                },
            },
            required: ['server', 'tool'],
            additionalProperties: false,
        },
        output: {
            schema: {
                type: 'object',
                additionalProperties: true,
            },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const server = readRequiredString(args.server, 'server');
            const tool = readRequiredString(args.tool, 'tool');
            return await postMcpGateway('/api/v1/mcp/tools/schema', { server, tool }, 'flock_mcp_schema', exec.signal);
        },
    };
    const mcpCallTool = {
        name: 'flock_mcp_call',
        description: 'Invoke a tool on a Flock-managed MCP server by server ID, tool name, and JSON object arguments.',
        parameters: {
            type: 'object',
            properties: {
                server: {
                    type: 'string',
                    description: 'Managed MCP server ID (from flock_mcp_list).',
                },
                tool: {
                    type: 'string',
                    description: 'Tool name to invoke on that MCP server.',
                },
                arguments: {
                    type: 'object',
                    description: 'Optional JSON object arguments matching the tool inputSchema.',
                    additionalProperties: true,
                },
            },
            required: ['server', 'tool'],
            additionalProperties: false,
        },
        output: {
            schema: {
                type: 'object',
                additionalProperties: true,
            },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const server = readRequiredString(args.server, 'server');
            const tool = readRequiredString(args.tool, 'tool');
            let toolArgs = {};
            if (args.arguments !== undefined) {
                if (typeof args.arguments !== 'object' ||
                    args.arguments === null ||
                    Array.isArray(args.arguments)) {
                    throw new Error('arguments must be a JSON object');
                }
                toolArgs = args.arguments;
            }
            return await postMcpGateway('/api/v1/mcp/tools/call', { server, tool, arguments: toolArgs }, 'flock_mcp_call', exec.signal);
        },
    };
    const goalTool = {
        name: 'flock_goal',
        description: 'Manage multi-peer Goal DAGs: operation="create" (submit flat DAG of tasks with blocked_by, optional lock_key & verify_cmd), "get" (inspect a goal by goal_id/room_id or list compact status), "report" (assigned worker reports done/continue with handoff/needs_input/failed), or "control" (origin/human runs approve/skip_verify/answer/retry/pause/resume/cancel; approve and skip_verify require human/admin).',
        parameters: {
            type: 'object',
            properties: {
                operation: {
                    type: 'string',
                    enum: ['create', 'get', 'list', 'report', 'control'],
                    description: 'Goal operation: create, get (or list), report, or control.',
                },
                title: { type: 'string', description: 'Goal title (for create).' },
                description: { type: 'string', description: 'Goal description (for create).' },
                acceptance: { type: 'string', description: 'Optional overall acceptance criteria (for create).' },
                workspace_path: { type: 'string', description: 'Absolute workspace directory path (for create).' },
                callback_mode: {
                    type: 'string',
                    enum: ['notify', 'inject'],
                    description: 'Optional callback mode for push_gui origin (default notify).',
                },
                lease_timeout_secs: { type: 'number', description: 'Optional lease timeout in seconds (default 900; nested child goals inherit parent timeout).' },
                parent_goal_id: { type: 'string', description: 'Optional parent goal ID when creating a nested child goal.' },
                parent_task_id: { type: 'string', description: 'Optional parent task ID when creating a nested child goal (auto-resolves parent_goal_id and guards against lock deadlocks).' },
                tasks: {
                    type: 'array',
                    description: 'Inline DAG tasks array (for create). Each item accepts key, title, instruction, assignee_peer, and optional blocked_by, lock_key, verify_cmd, loop ({ enabled, max_rounds, fresh_session, max_handoff_chars, max_duration_secs, max_stagnant_rounds, stop_file, rotation: [{peer, role, model}] }), per-task workspace_path, and projection ({ projection_id, base_revision }).',
                    items: { type: 'object', additionalProperties: true },
                },
                goal_id: { type: 'string', description: 'Goal ID (for get or control).' },
                room_id: { type: 'string', description: 'Room ID filter (for get).' },
                status_filter: { type: 'string', description: 'Optional goal status filter (for list/get).' },
                action: {
                    type: 'string',
                    enum: ['approve', 'skip_verify', 'answer', 'retry', 'pause', 'resume', 'cancel', 'renew_lease'],
                    description: 'Control action (for control; approve/skip_verify require human/admin; renew_lease allowed for worker/origin/human).',
                },
                text: { type: 'string', description: 'Answer text or cancellation reason (for control).' },
                task_id: { type: 'string', description: 'Task ID (for report, control answer/retry, or task approve).' },
                status: {
                    type: 'string',
                    enum: ['done', 'continue', 'needs_input', 'failed'],
                    description: 'Worker report status (for report).',
                },
                handoff: { type: 'string', description: 'Required for continue. End the turn immediately after reporting.' },
                summary: { type: 'string', description: 'Concise delivery summary (for report).' },
                question: { type: 'string', description: 'Clarification question (for report needs_input).' },
            },
            required: ['operation'],
            additionalProperties: false,
        },
        output: {
            schema: {
                type: 'object',
                additionalProperties: true,
            },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const op = readRequiredString(args.operation, 'operation').toLowerCase();
            const fromSession = sessionIdOf(exec.agent);
            const peerHeaders = {
                'content-type': 'application/json',
                'x-flock-peer': peerId,
            };
            if (op === 'create') {
                const title = readRequiredString(args.title, 'title');
                const description = readRequiredString(args.description, 'description');
                const workspacePath = readRequiredString(args.workspace_path, 'workspace_path');
                if (!Array.isArray(args.tasks) || args.tasks.length === 0) {
                    throw new Error('tasks must be a non-empty array');
                }
                const payload = {
                    title,
                    description,
                    workspace_path: workspacePath,
                    from_peer: peerId,
                    ...(fromSession !== undefined ? { from_session: fromSession } : {}),
                    ...(readOptionalTrimmedString(args.acceptance) !== undefined
                        ? { acceptance: readOptionalTrimmedString(args.acceptance) }
                        : {}),
                    ...(readOptionalTrimmedString(args.callback_mode) !== undefined
                        ? { callback_mode: readOptionalTrimmedString(args.callback_mode) }
                        : {}),
                    ...(typeof args.lease_timeout_secs === 'number'
                        ? { lease_timeout_secs: Math.floor(args.lease_timeout_secs) }
                        : {}),
                    ...(readOptionalTrimmedString(args.parent_goal_id) !== undefined
                        ? { parent_goal_id: readOptionalTrimmedString(args.parent_goal_id) }
                        : {}),
                    ...(readOptionalTrimmedString(args.parent_task_id) !== undefined
                        ? { parent_task_id: readOptionalTrimmedString(args.parent_task_id) }
                        : {}),
                    tasks: args.tasks,
                };
                return await fetchJson(`${httpUrl}/api/v1/goals`, {
                    method: 'POST',
                    headers: peerHeaders,
                    body: JSON.stringify(payload),
                    signal: exec.signal,
                }, 'flock_goal');
            }
            if (op === 'get' || op === 'list') {
                const goalId = readOptionalTrimmedString(args.goal_id);
                if (goalId !== undefined) {
                    return await fetchJson(`${httpUrl}/api/v1/goals/${encodeURIComponent(goalId)}`, {
                        method: 'GET',
                        headers: { 'x-flock-peer': peerId },
                        signal: exec.signal,
                    }, 'flock_goal');
                }
                const statusFilter = readOptionalTrimmedString(args.status_filter);
                const roomId = readOptionalTrimmedString(args.room_id);
                const qs = new URLSearchParams();
                if (statusFilter !== undefined)
                    qs.set('status', statusFilter);
                const url = `${httpUrl}/api/v1/goals${qs.size > 0 ? `?${qs.toString()}` : ''}`;
                const list = (await fetchJson(url, {
                    method: 'GET',
                    headers: { 'x-flock-peer': peerId },
                    signal: exec.signal,
                }, 'flock_goal'));
                if (roomId !== undefined && Array.isArray(list)) {
                    const matched = list.find((d) => d.goal?.room_id === roomId);
                    if (!matched) {
                        throw new Error(`no goal associated with room '${roomId}'`);
                    }
                    return matched;
                }
                return { goals: Array.isArray(list) ? list : [] };
            }
            if (op === 'report') {
                const taskId = readRequiredString(args.task_id, 'task_id');
                const status = readRequiredString(args.status, 'status');
                const payload = {
                    status,
                    from_peer: peerId,
                    ...(fromSession !== undefined ? { session_id: fromSession } : {}),
                    ...(readOptionalTrimmedString(args.handoff) !== undefined
                        ? { handoff: readOptionalTrimmedString(args.handoff) }
                        : {}),
                    ...(readOptionalTrimmedString(args.summary) !== undefined
                        ? { summary: readOptionalTrimmedString(args.summary) }
                        : {}),
                    ...(readOptionalTrimmedString(args.question) !== undefined
                        ? { question: readOptionalTrimmedString(args.question) }
                        : {}),
                };
                const result = await fetchJson(`${httpUrl}/api/v1/goals/tasks/${encodeURIComponent(taskId)}/report`, {
                    method: 'POST',
                    headers: peerHeaders,
                    body: JSON.stringify(payload),
                    signal: exec.signal,
                }, 'flock_goal');
                options.onGoalReportSuccess?.(fromSession);
                return result;
            }
            if (op === 'control') {
                const goalId = readRequiredString(args.goal_id, 'goal_id');
                const action = readRequiredString(args.action, 'action');
                const payload = {
                    action,
                    from_peer: peerId,
                    ...(readOptionalTrimmedString(args.task_id) !== undefined
                        ? { task_id: readOptionalTrimmedString(args.task_id) }
                        : {}),
                    ...(readOptionalTrimmedString(args.text) !== undefined
                        ? { text: readOptionalTrimmedString(args.text) }
                        : {}),
                };
                return await fetchJson(`${httpUrl}/api/v1/goals/${encodeURIComponent(goalId)}/control`, {
                    method: 'POST',
                    headers: peerHeaders,
                    body: JSON.stringify(payload),
                    signal: exec.signal,
                }, 'flock_goal');
            }
            throw new Error(`unsupported flock_goal operation '${op}'`);
        },
    };
    const scheduleTool = {
        name: 'flock_schedule',
        description: 'Schedule prompts for Flock sessions. Create requires name, trigger, prompt, and targets. Use list to find an id for get, update, delete, run_now, or runs. On update, clear_room_id and clear_default_cwd reset the room and working directory respectively.',
        parameters: {
            type: 'object',
            properties: {
                operation: {
                    type: 'string',
                    enum: ['create', 'list', 'get', 'update', 'delete', 'run_now', 'runs'],
                },
                id: { type: 'string' },
                name: { type: 'string' },
                enabled: { type: 'boolean' },
                trigger: {
                    type: 'object',
                    properties: {
                        kind: { type: 'string', enum: ['once', 'interval', 'cron'] },
                        run_at_ms: { type: 'integer', description: 'Unix time in milliseconds for once.' },
                        every_secs: { type: 'integer', minimum: 10, description: 'Seconds between runs for interval.' },
                        expr: { type: 'string', description: 'Five cron fields (minute hour day-of-month month day-of-week).' },
                        timezone: {
                            anyOf: [{ type: 'string' }, { type: 'null' }],
                            description: 'Optional cron timezone such as local, UTC, +08:00, or -05:00.',
                        },
                    },
                    required: ['kind'],
                    additionalProperties: false,
                },
                prompt: { type: 'string' },
                targets: {
                    type: 'array',
                    minItems: 1,
                    description: 'Peer IDs or routes. Omit session_strategy for auto. Use new with optional title and cwd, or existing with session_id to pin sessions, even on the same peer. Set fallback_to_new to true to open a session if the pinned one is missing.',
                    items: {
                        anyOf: [
                            { type: 'string' },
                            {
                                type: 'object',
                                properties: {
                                    peer_id: { type: 'string' },
                                    session_strategy: {
                                        anyOf: [
                                            { type: 'null' },
                                            { type: 'string', enum: ['auto'] },
                                            {
                                                type: 'object',
                                                properties: {
                                                    kind: { type: 'string', enum: ['auto', 'new', 'existing'] },
                                                    title: { type: 'string' },
                                                    cwd: { type: 'string' },
                                                    session_id: { type: 'string' },
                                                    fallback_to_new: { type: 'boolean' },
                                                },
                                                required: ['kind'],
                                                additionalProperties: false,
                                            },
                                        ],
                                    },
                                },
                                required: ['peer_id'],
                                additionalProperties: false,
                            },
                        ],
                    },
                },
                room_mode: {
                    type: 'string',
                    enum: scheduleRoomModes,
                    description: 'reuse_bound_room keeps runs together. new_room_per_run opens a room for each run.',
                },
                room_id: { type: 'string' },
                clear_room_id: { type: 'boolean', description: 'Clear the bound room on update.' },
                default_cwd: { type: 'string' },
                clear_default_cwd: { type: 'boolean', description: 'Clear the default working directory on update.' },
                limit: { type: 'integer', minimum: 1, description: 'Maximum number of runs to return (default 50).' },
            },
            required: ['operation'],
            additionalProperties: false,
        },
        output: {
            schema: { type: 'object', additionalProperties: true },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const operation = readRequiredString(args.operation, 'operation').toLowerCase();
            const baseUrl = `${httpUrl}/api/v1/schedules`;
            const signal = exec.signal;
            const itemUrl = () => {
                const id = readRequiredString(args.id, 'id');
                // URL parsers resolve dot segments even after encodeURIComponent.
                if (id === '.' || id === '..')
                    throw new Error('id cannot be a "." or ".." path segment');
                return `${baseUrl}/${encodeURIComponent(id)}`;
            };
            if (operation === 'list') {
                return await fetchJson(baseUrl, { method: 'GET', signal }, 'flock_schedule');
            }
            if (operation === 'create' || operation === 'update') {
                const creating = operation === 'create';
                return await fetchJson(creating ? baseUrl : itemUrl(), {
                    method: creating ? 'POST' : 'PATCH',
                    headers: { 'content-type': 'application/json' },
                    body: JSON.stringify(schedulePayload(operation, args)),
                    signal,
                }, 'flock_schedule');
            }
            if (operation === 'get' || operation === 'delete') {
                const method = operation === 'get' ? 'GET' : 'DELETE';
                return await fetchJson(itemUrl(), { method, signal }, 'flock_schedule');
            }
            if (operation === 'run_now') {
                return await fetchJson(`${itemUrl()}/run`, { method: 'POST', signal }, 'flock_schedule');
            }
            if (operation === 'runs') {
                const params = new URLSearchParams();
                const limit = args.limit;
                if (limit !== undefined) {
                    if (typeof limit !== 'number' || !Number.isSafeInteger(limit) || limit < 1) {
                        throw new Error(`limit must be a positive integer no greater than ${Number.MAX_SAFE_INTEGER}`);
                    }
                    params.set('limit', String(limit));
                }
                const url = withQuery(`${itemUrl()}/runs`, params);
                return await fetchJson(url, { method: 'GET', signal }, 'flock_schedule');
            }
            throw new Error(`unsupported flock_schedule operation '${operation}'`);
        },
    };
    const workspaceTool = {
        name: 'flock_workspace',
        description: 'Manage cross-machine workspace projections (isolated remote sandboxes with BLAKE3 content-addressed manifests, hard secret deny-list, backup-before-auto-apply, and storage GC): operation="preview" | "seed" | "status" | "diff" | "apply" | "rollback" | "storage" | "cleanup". Note: apply/rollback/cleanup require human/admin authorization.',
        parameters: {
            type: 'object',
            properties: {
                operation: {
                    type: 'string',
                    enum: ['preview', 'seed', 'status', 'diff', 'apply', 'rollback', 'storage', 'cleanup'],
                    description: 'Workspace projection operation.',
                },
                workspace_path: {
                    type: 'string',
                    description: 'Local workspace directory path (for preview or seed).',
                },
                peer_hub_id: {
                    type: 'string',
                    description: 'Remote worker hub ID, peer_prefix, or node_id (for seed).',
                },
                projection_id: {
                    type: 'string',
                    description: 'Projection ID (optional for preview/seed/status/cleanup; required for diff/apply/rollback).',
                },
                confirmed: {
                    type: 'boolean',
                    description: 'Explicit first-seed confirmation flag (for seed; defaults to false).',
                },
                init_git_baseline: {
                    type: 'boolean',
                    description: 'Initialize synthetic git baseline inside remote sandbox with empty hooksPath (for seed; defaults to true).',
                },
                refresh: {
                    type: 'boolean',
                    description: 'Pull latest candidate manifest/diff from remote worker before computing diff (for diff).',
                },
                gc_only: {
                    type: 'boolean',
                    description: 'When true (or when projection_id is omitted), run storage GC instead of deleting a specific projection (for cleanup).',
                },
            },
            required: ['operation'],
            additionalProperties: false,
        },
        output: {
            schema: {
                type: 'object',
                additionalProperties: true,
            },
            render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
        },
        execute: async (args, exec) => {
            const op = readRequiredString(args.operation, 'operation').toLowerCase();
            const peerHeaders = {
                'content-type': 'application/json',
                'x-flock-peer': peerId,
            };
            if (op === 'preview') {
                const workspacePath = readRequiredString(args.workspace_path, 'workspace_path');
                const projectionId = readOptionalTrimmedString(args.projection_id);
                return await fetchJson(`${httpUrl}/api/v1/workspaces/projections/preview`, {
                    method: 'POST',
                    headers: peerHeaders,
                    body: JSON.stringify({
                        workspace_path: workspacePath,
                        ...(projectionId !== undefined ? { projection_id: projectionId } : {}),
                    }),
                    signal: exec.signal,
                }, 'flock_workspace');
            }
            if (op === 'seed') {
                const workspacePath = readRequiredString(args.workspace_path, 'workspace_path');
                const peerHubId = readRequiredString(args.peer_hub_id, 'peer_hub_id');
                const projectionId = readOptionalTrimmedString(args.projection_id);
                return await fetchJson(`${httpUrl}/api/v1/workspaces/projections/seed`, {
                    method: 'POST',
                    headers: peerHeaders,
                    body: JSON.stringify({
                        workspace_path: workspacePath,
                        peer_hub_id: peerHubId,
                        ...(projectionId !== undefined ? { projection_id: projectionId } : {}),
                        ...(typeof args.confirmed === 'boolean' ? { confirmed: args.confirmed } : {}),
                        ...(typeof args.init_git_baseline === 'boolean'
                            ? { init_git_baseline: args.init_git_baseline }
                            : {}),
                    }),
                    signal: exec.signal,
                }, 'flock_workspace');
            }
            if (op === 'status') {
                const projectionId = readOptionalTrimmedString(args.projection_id);
                const list = (await fetchJson(`${httpUrl}/api/v1/workspaces/projections`, {
                    method: 'GET',
                    headers: { 'x-flock-peer': peerId },
                    signal: exec.signal,
                }, 'flock_workspace'));
                const items = Array.isArray(list) ? list : [];
                if (projectionId !== undefined) {
                    const matched = items.find((item) => item.id === projectionId);
                    if (!matched) {
                        throw new Error(`unknown workspace projection '${projectionId}'`);
                    }
                    return matched;
                }
                return { projections: items };
            }
            if (op === 'diff') {
                const projectionId = readRequiredString(args.projection_id, 'projection_id');
                const qs = args.refresh === true ? '?refresh=true' : '';
                return await fetchJson(`${httpUrl}/api/v1/workspaces/projections/${encodeURIComponent(projectionId)}/diff${qs}`, {
                    method: 'GET',
                    headers: { 'x-flock-peer': peerId },
                    signal: exec.signal,
                }, 'flock_workspace');
            }
            if (op === 'apply') {
                const projectionId = readRequiredString(args.projection_id, 'projection_id');
                return await fetchJson(`${httpUrl}/api/v1/workspaces/projections/${encodeURIComponent(projectionId)}/apply`, {
                    method: 'POST',
                    headers: peerHeaders,
                    body: '{}',
                    signal: exec.signal,
                }, 'flock_workspace');
            }
            if (op === 'rollback') {
                const projectionId = readRequiredString(args.projection_id, 'projection_id');
                return await fetchJson(`${httpUrl}/api/v1/workspaces/projections/${encodeURIComponent(projectionId)}/rollback`, {
                    method: 'POST',
                    headers: peerHeaders,
                    body: '{}',
                    signal: exec.signal,
                }, 'flock_workspace');
            }
            if (op === 'storage') {
                return await fetchJson(`${httpUrl}/api/v1/workspaces/storage`, {
                    method: 'GET',
                    headers: { 'x-flock-peer': peerId },
                    signal: exec.signal,
                }, 'flock_workspace');
            }
            if (op === 'cleanup') {
                const projectionId = readOptionalTrimmedString(args.projection_id);
                const gcOnly = args.gc_only === true;
                if (!gcOnly && projectionId !== undefined) {
                    return await fetchJson(`${httpUrl}/api/v1/workspaces/projections/${encodeURIComponent(projectionId)}`, {
                        method: 'DELETE',
                        headers: { 'x-flock-peer': peerId },
                        signal: exec.signal,
                    }, 'flock_workspace');
                }
                return await fetchJson(`${httpUrl}/api/v1/workspaces/storage/gc`, {
                    method: 'POST',
                    headers: peerHeaders,
                    body: '{}',
                    signal: exec.signal,
                }, 'flock_workspace');
            }
            throw new Error(`unsupported flock_workspace operation '${op}'`);
        },
    };
    return [
        rosterTool,
        listSessionsTool,
        sendTool,
        waitInboxTool,
        roomHistoryTool,
        sessionGraphTool,
        mcpListTool,
        mcpSchemaTool,
        mcpCallTool,
        goalTool,
        scheduleTool,
        memoryTool,
        worktreeTool,
        workspaceTool,
    ];
}
export function registerFlockTools(tools, options = {}) {
    if (tools === undefined) {
        options.onLog?.('tools service unavailable; Flock tools not registered');
        return () => { };
    }
    const definitions = createFlockToolDefinitions(options);
    const disposers = definitions.map((def) => tools.register(def));
    return () => {
        for (const dispose of disposers) {
            try {
                dispose();
            }
            catch {
                // Ignore teardown errors.
            }
        }
    };
}
//# sourceMappingURL=tools.js.map