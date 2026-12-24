/**
 * Native DSH tools registered into `ctx.tools` for Flock multi-agent communication
 * and unified MCP gateway access.
 *
 * Registers:
 * - `flock_roster`
 * - `flock_list_sessions`
 * - `flock_send` (extracts `from_session` from `exec.agent` so replies route back)
 * - `flock_room_history`
 * - `flock_sessiongraph`
 * - `flock_mcp_list`
 * - `flock_mcp_schema`
 * - `flock_mcp_call`
 * - `flock_goal`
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
    try {
        response = await fetchImpl(url, { ...init, headers, signal });
        text = await response.text();
    }
    finally {
        cleanup();
    }
    if (!response.ok) {
        throw new Error(`Flock HTTP ${response.status} ${response.statusText}: ${text || url}`);
    }
    if (!text)
        return null;
    try {
        return JSON.parse(text);
    }
    catch (error) {
        const preview = text.length > 200 ? `${text.slice(0, 200)}…` : text;
        const reason = error instanceof Error ? error.message : String(error);
        throw new Error(`Flock HTTP ${response.status} returned malformed JSON from ${url}: ${reason} (body: ${preview})`);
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
        description: 'Send a non-blocking message to one or more Flock peer targets (antigravity, dsh, chatgpt, claude, grok, codebuddy_cn, zcode, qoder, kimi, or "human" when replying directly in a Flock room) using Auto, Existing { session_id }, or New { title, cwd } session strategies. Automatically attaches this DSH session ID so replies route back to this window. Note: calling flock_send suppresses automatic turn_completed fallback text for that turn to prevent closing-chatter echo; call flock_send again if you have additional updates in the same turn. Subagent sessions are isolated and excluded from Flock room streaming.',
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
                    description: 'Optional local peer filter to exclude your own messages (defaults to "dsh").',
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
            const excludePeer = readOptionalTrimmedString(args.peer_id) ?? 'dsh';
            const rawTimeout = typeof args.timeout_secs === 'number' && Number.isFinite(args.timeout_secs)
                ? Math.floor(args.timeout_secs)
                : 55;
            const timeoutSecs = Math.max(1, Math.min(1800, rawTimeout));
            const params = new URLSearchParams();
            if (afterMessageId !== undefined)
                params.set('after_message_id', afterMessageId);
            if (excludePeer !== '')
                params.set('exclude_peer', excludePeer);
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
            const query = limit !== undefined ? `?limit=${limit}` : '';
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
        description: 'Search and inspect cross-harness session history (dsh, antigravity, chatgpt, claude, grok, codebuddy, zcode, qoder, kimi, flock_rooms) with Chinese bigram + BM25 search. Supports 9 operations: search, session, event, trace, timeline, workspaces, status, touched, index.',
        parameters: {
            type: 'object',
            properties: {
                operation: {
                    type: 'string',
                    description: 'Operation to execute (default "search"): search | session | event | trace | timeline | workspaces | status | touched | index.',
                },
                query: {
                    type: 'string',
                    description: 'Search query (Chinese bigrams or English terms) or path filter for touched.',
                },
                session_id: {
                    type: 'string',
                    description: 'Session ID (or unique prefix) for session, event, trace, or search filter.',
                },
                workspace: {
                    type: 'string',
                    description: 'Filter by workspace path (exact, or prefix when ending with "/").',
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
                    type: 'number',
                    description: 'Inclusive lower timestamp bound (epoch ms or seconds).',
                },
                until: {
                    type: 'number',
                    description: 'Inclusive upper timestamp bound (epoch ms or seconds).',
                },
                kinds: {
                    type: 'array',
                    items: { type: 'string' },
                    description: 'Entry kind filter: user, assistant, tool, title.',
                },
                limit: {
                    type: 'number',
                    description: 'Maximum results to return.',
                },
                offset: {
                    type: 'number',
                    description: 'Pagination offset.',
                },
                dedupe_by_session: {
                    type: 'boolean',
                    description: 'Keep only best hit per session when searching (default true).',
                },
                seq: {
                    type: 'number',
                    description: 'Entry sequence number for operation="event".',
                },
                window_before: {
                    type: 'number',
                    description: 'Context entries before seq for operation="event".',
                },
                window_after: {
                    type: 'number',
                    description: 'Context entries after seq for operation="event".',
                },
                depth: {
                    type: 'number',
                    description: 'Max descendant depth for operation="trace".',
                },
                max_snippet_chars: {
                    type: 'number',
                    description: 'Max characters per rendered snippet.',
                },
                force: {
                    type: 'boolean',
                    description: 'Force full index rebuild when operation="index".',
                },
                node: {
                    type: 'string',
                    description: 'Optional federation node filter: "all" (default for search/timeline/workspaces/status; merges local + online remote nodes), "local", or a remote hub ID / peer prefix (e.g. "win").',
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
                'query',
                'session_id',
                'workspace',
                'source',
                'since',
                'until',
                'kinds',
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
        description: 'Manage multi-peer Goal DAGs: operation="create" (submit flat DAG of tasks with blocked_by, optional lock_key & verify_cmd), "get" (inspect a goal by goal_id/room_id or list compact status), "report" (assigned worker reports done/needs_input/failed), or "control" (origin/human runs approve/skip_verify/answer/retry/pause/resume/cancel; approve and skip_verify require human/admin).',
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
                    description: 'Inline DAG tasks array (for create). Each item accepts key, title, instruction, assignee_peer, and optional blocked_by, lock_key, verify_cmd, per-task workspace_path, and projection ({ projection_id, base_revision }).',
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
                    enum: ['done', 'needs_input', 'failed'],
                    description: 'Worker report status (for report).',
                },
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