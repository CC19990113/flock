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
import { type AssistantStreamPayload, type Disposer, type FlockContext } from './services.ts';
import { FlockWsClient, type RpcRequestMessage, type SessionRef } from './ws-client.ts';
/** Cordis plugin name. */
export declare const name = "dsh-plugin-flock";
/** Host services required by this plugin. */
export declare const inject: readonly ["sessionController", "sessions", "workspaceRegistry", "tools"];
export interface FlockPluginConfig {
    readonly wsUrl?: string;
    readonly httpUrl?: string;
    readonly peerId?: string;
    readonly authToken?: string;
    readonly initialBackoffMs?: number;
    readonly maxBackoffMs?: number;
    readonly pingIntervalMs?: number;
    readonly pongTimeoutMs?: number;
    readonly snapshotDebounceMs?: number;
    readonly requestTimeoutMs?: number;
    readonly toolStepEndFallbackMs?: number;
}
export interface FlockInternals {
    readonly fetchImpl?: typeof fetch;
    readonly onLog?: (message: string) => void;
}
/** Normalize a timestamp (epoch ms or seconds) to Unix seconds. */
export declare function normalizeUnixSeconds(raw?: number): number;
export declare class FlockRuntime {
    #private;
    constructor(ctx: FlockContext, config?: FlockPluginConfig, internals?: FlockInternals);
    get wsClient(): FlockWsClient;
    start(): void;
    stop(): void;
    scheduleSessionsSnapshot(): void;
    onSessionCreated(payload?: unknown): void;
    onSessionAdded(payload?: unknown): void;
    onSessionRemoved(payload?: unknown): void;
    onSessionArchived(payload?: unknown): void;
    onSessionStatus(sessionIdRaw: unknown, isRunningRaw?: unknown): void;
    onSessionError(payload?: unknown, err?: unknown): void;
    registerTools(): Disposer;
    bindSessionToFlockRoom(sessionId: string, roomId: string, messageId?: string): void;
    listSessions(): Promise<SessionRef[]>;
    publishSessionsSnapshot(): Promise<void>;
    handleRpcRequest(req: RpcRequestMessage): Promise<unknown>;
    onAssistantFrame(payload: AssistantStreamPayload): void;
    approvalListener(): <T>(request: unknown, next: () => Promise<T>) => Promise<T>;
    questionListener(): <T>(request: unknown, next: () => Promise<T>) => Promise<T>;
}
/**
 * Cordis plugin entry point.
 */
export declare function apply(ctx: FlockContext, config?: FlockPluginConfig, internals?: FlockInternals): void;
//# sourceMappingURL=host.d.ts.map