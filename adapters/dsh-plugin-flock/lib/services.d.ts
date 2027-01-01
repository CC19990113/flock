/**
 * Local declarations for the DeepSeek Harness (DSH) host services consumed by
 * `dsh-plugin-flock`.
 *
 * Declared locally rather than imported from internal `@deepseek-ai/*` packages
 * so the bundle stays standalone and installable into any DSH profile.
 *
 * Zero-Interference Invariant: this module intentionally omits `selectModel`,
 * `modelCatalog`, `projections`, and all model/provider/Magpie surfaces. Flock
 * manages communication only.
 *
 * @module dsh-plugin-flock/services
 */
/** Session identifiers DSH mints look like `session-<uuid>`. */
export type SessionId = string;
/** One entry from `sessionController.list()`. */
export interface SessionSummary {
    readonly sessionId: SessionId;
    readonly title?: string;
    readonly updatedAt: number;
    readonly cwd?: string;
    readonly workspacePath?: string;
    readonly runState?: string;
    readonly summary?: string;
    readonly agentPreset?: string;
    readonly origin?: string;
    readonly parentSession?: string;
    readonly delegationDepth?: number;
}
/**
 * The communication-only subset of DSH's session controller.
 *
 * `selectModel` is deliberately absent to enforce the Zero-Interference Invariant.
 */
export interface SessionControllerService {
    /**
     * Create a session.
     *
     * CRITICAL: `workspaceId` and `cwd` are mutually exclusive — callers MUST pass
     * `workspaceId` OR `cwd`, never both.
     */
    create(request: {
        readonly sessionId?: SessionId;
        readonly cwd?: string;
        readonly workspaceId?: string;
        readonly agentPreset?: string;
    }): Promise<{
        readonly sessionId: SessionId;
        readonly agentPreset?: string;
    }>;
    /**
     * Submit a user message to a session.
     *
     * Flock always passes `mode: 'queue'` so it never interrupts an in-flight turn.
     */
    prompt(request: {
        readonly requestId: string;
        readonly sessionId: SessionId;
        readonly mode: 'queue' | 'steer';
        readonly content: readonly {
            readonly type: 'text';
            readonly text: string;
        }[];
        readonly clientTimeZone?: string;
    }, signal: AbortSignal): Promise<{
        readonly accepted: true;
    }>;
    /** Recent sessions, newest first. */
    list(request: object, signal: AbortSignal): Promise<{
        readonly items?: readonly SessionSummary[];
    } | readonly SessionSummary[]>;
    /** Abort the session's current work. */
    cancel(request: {
        readonly sessionId: SessionId;
    }): Promise<unknown>;
    /** Optional: rename a session's display title without mutating workspace titles. */
    rename?(request: {
        readonly sessionId: SessionId;
        readonly title: string;
    }): Promise<unknown>;
}
/** One registered DSH Workspace. */
export interface Workspace {
    readonly id: string;
    readonly path: string;
    readonly title: string;
    setTitle(title: string): Promise<void>;
}
/** The DSH Workspace registry. */
export interface WorkspaceRegistryService {
    resolveByPath(path: string): Promise<Workspace | undefined>;
    create(path: string): Promise<Workspace>;
    get(id: string): Workspace | undefined;
    list(): readonly Workspace[];
    readonly archivedSessionIds?: readonly string[];
}
/** Live session registry, used to read a session's header. */
export interface SessionsService {
    get(id: SessionId): {
        readonly header?: {
            readonly cwd?: string;
            readonly title?: string;
            readonly agentPreset?: string;
            readonly origin?: string;
            readonly parentSession?: string;
            readonly delegationDepth?: number;
        };
    } | undefined;
}
/** One handler registration's disposer. */
export type Disposer = () => void;
/** One tool as the DSH registry accepts it. */
export interface ToolDefinition {
    readonly name: string;
    readonly description: string;
    readonly parameters: {
        readonly type: 'object';
        readonly properties: Record<string, unknown>;
        readonly required?: readonly string[];
        readonly additionalProperties?: boolean;
    };
    readonly output: {
        readonly schema: Record<string, unknown>;
        readonly render: (args: Record<string, unknown>, value: unknown) => readonly unknown[];
    };
    execute(args: Record<string, unknown>, exec: {
        readonly signal?: AbortSignal;
        readonly agent?: unknown;
    }): Promise<unknown>;
}
/** The DSH tool registry. */
export interface ToolsService {
    register(definition: ToolDefinition): Disposer;
}
/** The Cordis context as `dsh-plugin-flock` uses it. */
export interface FlockContext {
    readonly sessionController: SessionControllerService;
    readonly sessions: SessionsService;
    readonly workspaceRegistry?: WorkspaceRegistryService;
    readonly tools?: ToolsService;
    effect(execute: () => void | (() => void)): void;
    get(name: string): unknown;
    provide(name: string, value: unknown): void;
    on(name: 'session/created', listener: (session: {
        readonly id?: string;
        readonly header?: {
            readonly cwd?: string;
            readonly title?: string;
            readonly agentPreset?: string;
            readonly origin?: string;
            readonly parentSession?: string;
            readonly delegationDepth?: number;
        };
    }) => void, options?: {
        readonly global?: boolean;
        readonly prepend?: boolean;
    }): (() => void) | void;
    on(name: 'api-session/added', listener: (summary: SessionSummary | {
        readonly sessionId?: SessionId;
    }) => void, options?: {
        readonly global?: boolean;
        readonly prepend?: boolean;
    }): (() => void) | void;
    on(name: 'api-session/removed', listener: (sessionId: SessionId | {
        readonly sessionId?: SessionId;
    }) => void, options?: {
        readonly global?: boolean;
        readonly prepend?: boolean;
    }): (() => void) | void;
    on(name: 'api-session/status', listener: (sessionId: SessionId, isRunning: boolean) => void, options?: {
        readonly global?: boolean;
        readonly prepend?: boolean;
    }): (() => void) | void;
    on(name: 'api-session/error', listener: (sessionId: SessionId | {
        readonly sessionId?: SessionId;
    }, err?: unknown) => void, options?: {
        readonly global?: boolean;
        readonly prepend?: boolean;
    }): (() => void) | void;
    on(name: 'workspace/session-archived', listener: (payload: SessionId | {
        readonly sessionId?: SessionId;
        readonly session?: {
            readonly id?: SessionId;
        };
    }) => void, options?: {
        readonly global?: boolean;
        readonly prepend?: boolean;
    }): (() => void) | void;
    on(name: 'agent/assistant-stream', listener: (payload: AssistantStreamPayload) => void, options?: {
        readonly global?: boolean;
        readonly prepend?: boolean;
    }): (() => void) | void;
    on<T>(name: 'approval/request', listener: (request: unknown, next: () => Promise<T>) => Promise<T>, options?: {
        readonly global?: boolean;
        readonly prepend?: boolean;
    }): (() => void) | void;
    on<T>(name: 'user-questions/request', listener: (request: unknown, next: () => Promise<T>) => Promise<T>, options?: {
        readonly global?: boolean;
        readonly prepend?: boolean;
    }): (() => void) | void;
    on(name: string, listener: (...args: unknown[]) => unknown, options?: {
        readonly global?: boolean;
        readonly prepend?: boolean;
    }): (() => void) | void;
}
/** One assistant stream frame from DSH. */
export interface AssistantStreamPayload {
    readonly agent?: {
        readonly session?: {
            readonly id?: unknown;
        };
    };
    readonly frame?: unknown;
}
/** Normalized counts only. Do not forward arbitrary provider metadata. */
export interface TurnUsage {
    input_tokens: number;
    output_tokens: number;
    cache_read_tokens: number;
    cache_write_tokens: number;
    total_tokens: number;
}
/** Interpreted meaning of a stream frame for Flock. */
export interface StreamFrame {
    usage?: TurnUsage;
    /** Session the frame belongs to, when the payload names one. */
    sessionId?: string;
    /** User-visible `text-delta` output (reasoning deltas are excluded from `text`). */
    text?: string;
    /** Reasoning / thinking delta text. */
    thinking?: string;
    /** Tool call invocation chunk (`tool-call`, `tool-call-start`, `tool-input-start`). */
    toolCall?: {
        callId?: string;
        name: string;
        input?: string;
    };
    /** Incremental tool call input delta (`tool-input-delta`, `tool-call-delta`). */
    toolInputDelta?: {
        callId?: string;
        delta: string;
    };
    /** Tool execution result chunk (`tool-result`). */
    toolResult?: {
        callId?: string;
        name?: string;
        output: string;
        isError?: boolean;
    };
    /** True only when `frame.type === 'end'`. */
    completed?: boolean;
    /** True when `frame.type === 'start'`. */
    started?: boolean;
    /** True when the frame signals an error, abort, or cancellation terminating the turn. */
    failed?: boolean;
    /** Optional error/abort detail when `failed` is true. */
    error?: string;
    /** Chunk kind when a chunk object is present, e.g. `text-delta`, `reasoning-delta`. */
    chunkType?: string;
    /** Diagnostic shape when a frame carries no chunk. */
    frameShape?: string;
}
/**
 * Extract the session ID from an agent object (`exec.agent` or stream `payload.agent`).
 */
export declare function sessionIdOf(agent: unknown): string | undefined;
/**
 * Extract the session, visible text, thinking, tool events, and lifecycle signal from an `agent/assistant-stream` payload.
 *
 * Reuses the exact defensive parsing pattern from `dsh-wechat`:
 * - Separates `text-delta` from `reasoning-delta`, `tool-call*`, and `tool-result`.
 * - Marks `completed: true` ONLY when `frame.type === 'end'` (never on `finish` or `block-end`).
 * - Marks `started: true` when `frame.type === 'start'`.
 */
export declare function readStreamFrame(payload: AssistantStreamPayload): StreamFrame;
//# sourceMappingURL=services.d.ts.map