/**
 * Reconnecting WebSocket client for the `dsh` adapter bus (`/ws/adapter/dsh`).
 *
 * Matches `flock_core::wire::WsAdapterMessage` and `flock_core::types::SessionRef`
 * byte-for-byte in JSON wire shape. Never crashes DSH if `flockd` is offline or
 * restarts: uses bounded exponential backoff with clean teardown on `stop()`.
 *
 * @module dsh-plugin-flock/ws-client
 */
import { readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import WebSocket from 'ws';
const DEFAULT_FLOCK_ADDR = '127.0.0.1:47200';
const DEFAULT_PEER_ID = 'dsh';
const DEFAULT_PING_INTERVAL_MS = 20_000;
const DEFAULT_PONG_TIMEOUT_MS = 10_000;
const MAX_PENDING_OUTBOUND = 64;
function shouldQueueOutbound(message) {
    switch (message.type) {
        case 'turn_completed':
        case 'session_state_changed':
        case 'approval_blocked':
        case 'sessions_snapshot':
            return true;
        case 'stream_delta':
            return message.kind === 'status' && message.is_error === true;
        default:
            return false;
    }
}
function resolveFlockAddr() {
    const raw = process.env.FLOCK_ADDR?.trim();
    if (!raw)
        return { hostPort: DEFAULT_FLOCK_ADDR, secure: false };
    const secure = /^https:\/\//i.test(raw) || /^wss:\/\//i.test(raw);
    const hostPort = raw.replace(/^(https?|wss?):\/\//i, '').replace(/\/+$/, '');
    return { hostPort: hostPort || DEFAULT_FLOCK_ADDR, secure };
}
export function resolveFlockWsUrl(override, peerId) {
    const trimmedOverride = override?.trim();
    if (trimmedOverride)
        return trimmedOverride;
    const envWs = process.env.FLOCK_WS_URL?.trim();
    if (envWs)
        return envWs;
    const { hostPort, secure } = resolveFlockAddr();
    const resolvedPeerId = peerId?.trim() || DEFAULT_PEER_ID;
    const scheme = secure ? 'wss' : 'ws';
    return `${scheme}://${hostPort}/ws/adapter/${encodeURIComponent(resolvedPeerId)}`;
}
export function resolveFlockHttpUrl(override) {
    const trimmedOverride = override?.trim();
    if (trimmedOverride)
        return trimmedOverride.replace(/\/+$/, '');
    const envHttp = process.env.FLOCK_HTTP_URL?.trim();
    if (envHttp)
        return envHttp.replace(/\/+$/, '');
    const { hostPort, secure } = resolveFlockAddr();
    const scheme = secure ? 'https' : 'http';
    return `${scheme}://${hostPort}`;
}
export function resolveFlockAuthToken(override) {
    if (override !== undefined) {
        const trimmed = override.trim();
        return trimmed.length > 0 ? trimmed : undefined;
    }
    const envToken = process.env.FLOCK_AUTH_TOKEN?.trim();
    if (envToken)
        return envToken;
    const flockHome = process.env.FLOCK_HOME?.trim() || join(homedir(), '.config', 'flock');
    const tokenPath = join(flockHome, 'auth.token');
    try {
        const fileToken = readFileSync(tokenPath, 'utf8').trim();
        return fileToken.length > 0 ? fileToken : undefined;
    }
    catch {
        return undefined;
    }
}
/**
 * Resilient WebSocket adapter client with exponential backoff reconnect.
 */
export class FlockWsClient {
    #url;
    #peerId;
    #adapterVersion;
    #capabilities;
    #authTokenOverride;
    #handshakeTimeoutMs;
    #initialBackoffMs;
    #maxBackoffMs;
    #pingIntervalMs;
    #pongTimeoutMs;
    #onConnected;
    #onDisconnected;
    #onRpcRequest;
    #onLog;
    #ws;
    #stopped = false;
    #reconnectTimer;
    #pingTimer;
    #pongTimer;
    #currentBackoffMs;
    #pendingOutbound = [];
    constructor(options = {}) {
        this.#peerId = options.peerId?.trim() || DEFAULT_PEER_ID;
        this.#url = resolveFlockWsUrl(options.url, this.#peerId);
        this.#adapterVersion = options.adapterVersion ?? '0.3.1';
        this.#capabilities = options.capabilities ?? ['coding', 'workspace', 'sessions', 'tools'];
        this.#authTokenOverride = options.authToken;
        this.#handshakeTimeoutMs = Math.max(50, options.handshakeTimeoutMs ?? 10_000);
        this.#initialBackoffMs = Math.max(50, options.initialBackoffMs ?? 500);
        this.#maxBackoffMs = Math.max(this.#initialBackoffMs, options.maxBackoffMs ?? 30_000);
        this.#pingIntervalMs =
            options.pingIntervalMs !== undefined
                ? Math.max(0, options.pingIntervalMs)
                : DEFAULT_PING_INTERVAL_MS;
        this.#pongTimeoutMs = Math.max(20, options.pongTimeoutMs ?? DEFAULT_PONG_TIMEOUT_MS);
        this.#currentBackoffMs = this.#initialBackoffMs;
        this.#onConnected = options.onConnected;
        this.#onDisconnected = options.onDisconnected;
        this.#onRpcRequest = options.onRpcRequest;
        this.#onLog = options.onLog;
    }
    get url() {
        return this.#url;
    }
    get connected() {
        return this.#ws !== undefined && this.#ws.readyState === WebSocket.OPEN;
    }
    get pendingOutboundCount() {
        return this.#pendingOutbound.length;
    }
    start() {
        this.#stopped = false;
        if (this.#ws !== undefined || this.#reconnectTimer !== undefined)
            return;
        this.#currentBackoffMs = this.#initialBackoffMs;
        this.#connect();
    }
    stop() {
        this.#stopped = true;
        this.#pendingOutbound.length = 0;
        this.#clearHeartbeatTimers();
        if (this.#reconnectTimer !== undefined) {
            clearTimeout(this.#reconnectTimer);
            this.#reconnectTimer = undefined;
        }
        const ws = this.#ws;
        this.#ws = undefined;
        if (ws !== undefined) {
            try {
                // terminate() may emit an async error while the upgrade is pending.
                // Identity checks make all late callbacks inert, including that error.
                if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) {
                    ws.terminate();
                }
            }
            catch {
                // Ignore teardown errors on already-closed sockets.
            }
        }
    }
    send(message) {
        const ws = this.#ws;
        if (ws === undefined || ws.readyState !== WebSocket.OPEN) {
            if (!this.#stopped && shouldQueueOutbound(message)) {
                this.#enqueueOutbound(message);
            }
            return false;
        }
        try {
            ws.send(JSON.stringify(message));
            return true;
        }
        catch (error) {
            this.#log(`ws send error: ${describeError(error)}`);
            if (!this.#stopped && shouldQueueOutbound(message)) {
                this.#enqueueOutbound(message);
            }
            return false;
        }
    }
    #enqueueOutbound(message) {
        if (message.type === 'sessions_snapshot') {
            const idx = this.#pendingOutbound.findIndex((m) => m.type === 'sessions_snapshot');
            if (idx !== -1) {
                this.#pendingOutbound[idx] = message;
                return;
            }
        }
        else if (message.type === 'session_state_changed') {
            const idx = this.#pendingOutbound.findIndex((m) => m.type === 'session_state_changed' && m.session_id === message.session_id);
            if (idx !== -1) {
                this.#pendingOutbound[idx] = message;
                return;
            }
        }
        if (this.#pendingOutbound.length >= MAX_PENDING_OUTBOUND) {
            this.#pendingOutbound.shift();
        }
        this.#pendingOutbound.push(message);
    }
    #flushPendingOutbound(ws) {
        while (this.#pendingOutbound.length > 0 && this.#ws === ws && ws.readyState === WebSocket.OPEN) {
            const next = this.#pendingOutbound[0];
            try {
                ws.send(JSON.stringify(next));
                this.#pendingOutbound.shift();
            }
            catch (error) {
                this.#log(`ws flush error: ${describeError(error)}`);
                break;
            }
        }
    }
    #connect() {
        if (this.#stopped)
            return;
        let ws;
        try {
            const token = resolveFlockAuthToken(this.#authTokenOverride);
            const handshakeTimeout = this.#handshakeTimeoutMs;
            ws =
                token !== undefined
                    ? new WebSocket(this.#url, { handshakeTimeout, headers: { Authorization: `Bearer ${token}` } })
                    : new WebSocket(this.#url, { handshakeTimeout });
        }
        catch (error) {
            this.#log(`ws connect threw: ${describeError(error)}`);
            this.#scheduleReconnect();
            return;
        }
        this.#ws = ws;
        ws.on('open', () => {
            if (this.#stopped || this.#ws !== ws)
                return;
            this.#currentBackoffMs = this.#initialBackoffMs;
            this.send({
                type: 'hello',
                peer_id: this.#peerId,
                adapter_version: this.#adapterVersion,
                capabilities: this.#capabilities,
            });
            this.#flushPendingOutbound(ws);
            this.#startHeartbeat(ws);
            if (this.#onConnected !== undefined) {
                void Promise.resolve(this.#onConnected()).catch((error) => {
                    this.#log(`onConnected error: ${describeError(error)}`);
                });
            }
        });
        ws.on('message', (data) => {
            if (this.#stopped || this.#ws !== ws)
                return;
            const text = rawDataToString(data);
            if (text === undefined)
                return;
            let parsed;
            try {
                parsed = JSON.parse(text);
            }
            catch {
                this.#log('ignored non-JSON ws frame');
                return;
            }
            if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed) || typeof parsed.type !== 'string')
                return;
            if (parsed.type === 'rpc_request' && (typeof parsed.id !== 'string' || !parsed.id.trim() ||
                typeof parsed.method !== 'string' || !parsed.method.trim()))
                return;
            if ((parsed.type === 'ping' || parsed.type === 'pong') && typeof parsed.ts !== 'number')
                return;
            this.#clearPongTimer();
            void this.#handleInbound(ws, parsed).catch(() => this.#log('ws inbound dispatch failed'));
        });
        ws.on('pong', () => {
            if (this.#stopped || this.#ws !== ws)
                return;
            this.#clearPongTimer();
        });
        ws.on('error', (error) => {
            if (this.#stopped || this.#ws !== ws)
                return;
            this.#log(`ws error (${this.#url}): ${describeError(error)}`);
        });
        ws.on('close', () => {
            if (this.#ws !== ws)
                return;
            this.#clearHeartbeatTimers();
            this.#ws = undefined;
            if (this.#onDisconnected !== undefined) {
                try {
                    this.#onDisconnected();
                }
                catch {
                    // Ignore callback error.
                }
            }
            if (!this.#stopped) {
                this.#scheduleReconnect();
            }
        });
    }
    async #handleInbound(ws, msg) {
        if (msg.type === 'ping') {
            const ts = typeof msg.ts === 'number' ? msg.ts : Date.now();
            this.send({ type: 'pong', ts });
            return;
        }
        if (msg.type === 'pong') {
            return;
        }
        if (msg.type === 'rpc_request') {
            const req = msg;
            const id = typeof req.id === 'string' ? req.id : '';
            if (id === '')
                return;
            if (this.#onRpcRequest === undefined) {
                this.send({
                    type: 'rpc_response',
                    id,
                    ok: false,
                    error: 'No RPC handler registered',
                });
                return;
            }
            try {
                const result = await this.#onRpcRequest(req);
                if (this.#stopped || this.#ws !== ws)
                    return;
                this.send({
                    type: 'rpc_response',
                    id,
                    ok: true,
                    result: result ?? null,
                });
            }
            catch (error) {
                if (this.#stopped || this.#ws !== ws)
                    return;
                this.send({
                    type: 'rpc_response',
                    id,
                    ok: false,
                    error: describeError(error),
                });
            }
        }
    }
    #startHeartbeat(ws) {
        this.#clearHeartbeatTimers();
        if (this.#pingIntervalMs <= 0)
            return;
        this.#pingTimer = setInterval(() => {
            if (this.#stopped || this.#ws !== ws || ws.readyState !== WebSocket.OPEN) {
                this.#clearHeartbeatTimers();
                return;
            }
            this.send({ type: 'ping', ts: Date.now() });
            if (this.#pongTimer === undefined) {
                this.#pongTimer = setTimeout(() => {
                    this.#pongTimer = undefined;
                    if (this.#stopped || this.#ws !== ws)
                        return;
                    this.#log(`ws pong timeout (${this.#pongTimeoutMs}ms); closing socket to reconnect`);
                    this.#clearHeartbeatTimers();
                    try {
                        ws.terminate();
                    }
                    catch {
                        // Ignore teardown errors.
                    }
                }, this.#pongTimeoutMs);
                this.#pongTimer.unref?.();
            }
        }, this.#pingIntervalMs);
        this.#pingTimer.unref?.();
    }
    #clearPongTimer() {
        if (this.#pongTimer !== undefined) {
            clearTimeout(this.#pongTimer);
            this.#pongTimer = undefined;
        }
    }
    #clearHeartbeatTimers() {
        if (this.#pingTimer !== undefined) {
            clearInterval(this.#pingTimer);
            this.#pingTimer = undefined;
        }
        this.#clearPongTimer();
    }
    #scheduleReconnect() {
        if (this.#stopped || this.#reconnectTimer !== undefined)
            return;
        const delay = this.#currentBackoffMs;
        this.#currentBackoffMs = Math.min(this.#maxBackoffMs, Math.round(this.#currentBackoffMs * 2));
        this.#reconnectTimer = setTimeout(() => {
            this.#reconnectTimer = undefined;
            this.#connect();
        }, delay);
        // Don't hold the Node process alive purely for a reconnect timer.
        this.#reconnectTimer.unref?.();
    }
    #log(message) {
        this.#onLog?.(message);
    }
}
function rawDataToString(data) {
    if (typeof data === 'string')
        return data;
    if (Buffer.isBuffer(data))
        return data.toString('utf8');
    if (Array.isArray(data))
        return Buffer.concat(data).toString('utf8');
    if (data instanceof ArrayBuffer)
        return Buffer.from(data).toString('utf8');
    return undefined;
}
export function describeError(error) {
    if (error instanceof Error)
        return error.message;
    return String(error);
}
//# sourceMappingURL=ws-client.js.map