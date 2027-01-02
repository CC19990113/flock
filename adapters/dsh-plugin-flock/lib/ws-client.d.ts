/**
 * Reconnecting WebSocket client for the `dsh` adapter bus (`/ws/adapter/dsh`).
 *
 * Matches `flock_core::wire::WsAdapterMessage` and `flock_core::types::SessionRef`
 * byte-for-byte in JSON wire shape. Never crashes DSH if `flockd` is offline or
 * restarts: uses bounded exponential backoff with clean teardown on `stop()`.
 *
 * @module dsh-plugin-flock/ws-client
 */
export type RunState = 'idle' | 'busy' | 'waiting_approval' | 'offline';
export interface SessionRef {
    readonly peer_id: string;
    readonly session_id: string;
    readonly title?: string;
    readonly workspace_path?: string;
    readonly run_state: RunState;
    readonly updated_at: number;
    readonly summary?: string;
}
export type StreamDeltaKind = 'text' | 'thinking' | 'tool_call' | 'tool_result' | 'status';
export type WsAdapterOutboundMessage = {
    readonly type: 'hello';
    readonly peer_id: string;
    readonly adapter_version?: string;
    readonly capabilities: readonly string[];
} | {
    readonly type: 'sessions_snapshot';
    readonly peer_id: string;
    readonly sessions: readonly SessionRef[];
} | {
    readonly type: 'session_state_changed';
    readonly peer_id: string;
    readonly session_id: string;
    readonly run_state: RunState;
    readonly failed_request_id?: string;
    readonly title?: string;
    readonly workspace_path?: string;
    readonly summary?: string;
} | {
    readonly type: 'stream_delta';
    readonly peer_id: string;
    readonly session_id: string;
    readonly room_id?: string;
    readonly message_id?: string;
    readonly request_id?: string;
    readonly kind?: StreamDeltaKind;
    readonly delta: string;
    readonly call_id?: string;
    readonly tool_name?: string;
    readonly tool_input?: string;
    readonly tool_output?: string;
    readonly is_error?: boolean;
} | {
    readonly type: 'turn_completed';
    readonly peer_id: string;
    readonly session_id: string;
    readonly room_id?: string;
    readonly message_id?: string;
    readonly request_id?: string;
    readonly token_usage?: import('./services.ts').TurnUsage;
    readonly content: string;
} | {
    readonly type: 'approval_blocked';
    readonly peer_id: string;
    readonly session_id: string;
    readonly room_id?: string;
    readonly reason: string;
    readonly request_id?: string;
} | {
    readonly type: 'rpc_response';
    readonly id: string;
    readonly ok: boolean;
    readonly result?: unknown;
    readonly error?: string;
} | {
    readonly type: 'ping';
    readonly ts: number;
} | {
    readonly type: 'pong';
    readonly ts: number;
};
export interface RpcRequestMessage {
    readonly type: 'rpc_request';
    readonly id: string;
    readonly method: string;
    readonly params?: unknown;
}
export type WsAdapterInboundMessage = RpcRequestMessage | {
    readonly type: 'ping';
    readonly ts: number;
} | {
    readonly type: 'pong';
    readonly ts: number;
} | {
    readonly type: string;
    readonly [key: string]: unknown;
};
export interface FlockWsClientOptions {
    readonly url?: string;
    readonly peerId?: string;
    readonly adapterVersion?: string;
    readonly capabilities?: readonly string[];
    readonly authToken?: string;
    readonly handshakeTimeoutMs?: number;
    readonly initialBackoffMs?: number;
    readonly maxBackoffMs?: number;
    readonly pingIntervalMs?: number;
    readonly pongTimeoutMs?: number;
    readonly onConnected?: () => void | Promise<void>;
    readonly onDisconnected?: () => void;
    readonly onRpcRequest?: (req: RpcRequestMessage) => Promise<unknown>;
    readonly onLog?: (message: string) => void;
}
export declare function resolveFlockWsUrl(override?: string, peerId?: string): string;
export declare function resolveFlockHttpUrl(override?: string): string;
export declare function resolveFlockAuthToken(override?: string): string | undefined;
/**
 * Resilient WebSocket adapter client with exponential backoff reconnect.
 */
export declare class FlockWsClient {
    #private;
    constructor(options?: FlockWsClientOptions);
    get url(): string;
    get connected(): boolean;
    get pendingOutboundCount(): number;
    start(): void;
    stop(): void;
    send(message: WsAdapterOutboundMessage): boolean;
}
export declare function describeError(error: unknown): string;
//# sourceMappingURL=ws-client.d.ts.map