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
export type SessionId = string

/** One entry from `sessionController.list()`. */
export interface SessionSummary {
  readonly sessionId: SessionId
  readonly title?: string
  readonly updatedAt: number
  readonly cwd?: string
  readonly workspacePath?: string
  readonly runState?: string
  readonly summary?: string
  readonly agentPreset?: string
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
    readonly sessionId?: SessionId
    readonly cwd?: string
    readonly workspaceId?: string
    readonly agentPreset?: string
  }): Promise<{ readonly sessionId: SessionId; readonly agentPreset?: string }>

  /**
   * Submit a user message to a session.
   *
   * Flock always passes `mode: 'queue'` so it never interrupts an in-flight turn.
   */
  prompt(
    request: {
      readonly requestId: string
      readonly sessionId: SessionId
      readonly mode: 'queue' | 'steer'
      readonly content: readonly { readonly type: 'text'; readonly text: string }[]
      readonly clientTimeZone?: string
    },
    signal: AbortSignal,
  ): Promise<{ readonly accepted: true }>

  /** Recent sessions, newest first. */
  list(
    request: object,
    signal: AbortSignal,
  ): Promise<{ readonly items?: readonly SessionSummary[] } | readonly SessionSummary[]>

  /** Abort the session's current work. */
  cancel(request: { readonly sessionId: SessionId }): Promise<unknown>
}

/** One registered DSH Workspace. */
export interface Workspace {
  readonly id: string
  readonly path: string
  readonly title: string
  setTitle(title: string): Promise<void>
}

/** The DSH Workspace registry. */
export interface WorkspaceRegistryService {
  resolveByPath(path: string): Promise<Workspace | undefined>
  create(path: string): Promise<Workspace>
  get(id: string): Workspace | undefined
  list(): readonly Workspace[]
  readonly archivedSessionIds?: readonly string[]
}

/** Live session registry, used to read a session's header. */
export interface SessionsService {
  get(id: SessionId):
    | {
        readonly header?: {
          readonly cwd?: string
          readonly title?: string
          readonly agentPreset?: string
        }
      }
    | undefined
}

/** One handler registration's disposer. */
export type Disposer = () => void

/** One tool as the DSH registry accepts it. */
export interface ToolDefinition {
  readonly name: string
  readonly description: string
  readonly parameters: {
    readonly type: 'object'
    readonly properties: Record<string, unknown>
    readonly required?: readonly string[]
    readonly additionalProperties?: boolean
  }
  readonly output: {
    readonly schema: Record<string, unknown>
    readonly render: (args: Record<string, unknown>, value: unknown) => readonly unknown[]
  }
  execute(
    args: Record<string, unknown>,
    exec: { readonly signal?: AbortSignal; readonly agent?: unknown },
  ): Promise<unknown>
}

/** The DSH tool registry. */
export interface ToolsService {
  register(definition: ToolDefinition): Disposer
}

/** The Cordis context as `dsh-plugin-flock` uses it. */
export interface FlockContext {
  readonly sessionController: SessionControllerService
  readonly sessions: SessionsService
  readonly workspaceRegistry?: WorkspaceRegistryService
  readonly tools?: ToolsService
  effect(execute: () => void | (() => void)): void
  get(name: string): unknown
  provide(name: string, value: unknown): void
  on(
    name: 'session/created',
    listener: (session: {
      readonly id?: string
      readonly header?: { readonly cwd?: string; readonly title?: string; readonly agentPreset?: string }
    }) => void,
  ): (() => void) | void
  on(
    name: 'agent/assistant-stream',
    listener: (payload: AssistantStreamPayload) => void,
    options?: { readonly global?: boolean; readonly prepend?: boolean },
  ): (() => void) | void
  on<T>(
    name: 'approval/request',
    listener: (request: unknown, next: () => Promise<T>) => Promise<T>,
    options?: { readonly global?: boolean; readonly prepend?: boolean },
  ): (() => void) | void
  on<T>(
    name: 'user-questions/request',
    listener: (request: unknown, next: () => Promise<T>) => Promise<T>,
    options?: { readonly global?: boolean; readonly prepend?: boolean },
  ): (() => void) | void
  on(
    name: string,
    listener: (...args: unknown[]) => unknown,
    options?: { readonly global?: boolean; readonly prepend?: boolean },
  ): (() => void) | void
}

/** One assistant stream frame from DSH. */
export interface AssistantStreamPayload {
  readonly agent?: { readonly session?: { readonly id?: unknown } }
  readonly frame?: unknown
}

/** Interpreted meaning of a stream frame for Flock. */
export interface StreamFrame {
  /** Session the frame belongs to, when the payload names one. */
  sessionId?: string
  /** User-visible `text-delta` output (reasoning deltas are excluded). */
  text?: string
  /** True only when `frame.type === 'end'`. */
  completed?: boolean
  /** True when `frame.type === 'start'`. */
  started?: boolean
  /** Chunk kind when a chunk object is present, e.g. `text-delta`, `reasoning-delta`. */
  chunkType?: string
  /** Diagnostic shape when a frame carries no chunk. */
  frameShape?: string
}

/**
 * Extract the session ID from an agent object (`exec.agent` or stream `payload.agent`).
 */
export function sessionIdOf(agent: unknown): string | undefined {
  if (typeof agent !== 'object' || agent === null) return undefined
  const candidate = (agent as { session?: { id?: unknown } }).session?.id
  return typeof candidate === 'string' && candidate.length > 0 ? candidate : undefined
}

/**
 * Extract the session, visible text, and lifecycle signal from an `agent/assistant-stream` payload.
 *
 * Reuses the exact defensive parsing pattern from `dsh-wechat`:
 * - Extracts ONLY `text-delta` text (excluding `reasoning-delta`, `block-start`, `block-end`, `finish`, `usage`).
 * - Marks `completed: true` ONLY when `frame.type === 'end'` (never on `finish` or `block-end`).
 * - Marks `started: true` when `frame.type === 'start'`.
 */
export function readStreamFrame(payload: AssistantStreamPayload): StreamFrame {
  const sessionId = sessionIdOf(payload.agent)
  const withId: StreamFrame = sessionId === undefined ? {} : { sessionId }

  const frame = payload.frame
  if (typeof frame !== 'object' || frame === null) return withId
  const record = frame as Record<string, unknown>

  if (record.type === 'end') return { ...withId, completed: true }
  if (record.type === 'start') {
    return {
      ...withId,
      started: true,
      frameShape: `frame:${Object.keys(record).join(',')};type=start`,
    }
  }

  const chunk = record.chunk
  if (typeof chunk !== 'object' || chunk === null) {
    return {
      ...withId,
      frameShape: `frame:${Object.keys(record).join(',')};type=${String(record.type)}`,
    }
  }

  const item = chunk as Record<string, unknown>
  const observed: StreamFrame = { ...withId, chunkType: String(item.type) }

  switch (item.type) {
    case 'text-delta':
      return typeof item.text === 'string' ? { ...withId, text: item.text, ...observed } : observed
    default:
      // `reasoning-delta`, `block-start`, `block-end`, `usage`, `finish`, etc.
      // Only `end` closes the turn; `finish` fires per model step across tool calls.
      return observed
  }
}
