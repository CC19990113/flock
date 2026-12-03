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
 *   `flock_send`, `flock_room_history`, `flock_sessiongraph`) that extract
 *   `exec.agent` session IDs.
 *
 * HARD RULE — Zero-Interference Invariant:
 * NEVER call `sessionController.selectModel`, NEVER touch model, provider,
 * Magpie settings, or API keys.
 *
 * @module dsh-plugin-flock/host
 */

import { randomUUID } from 'node:crypto'

import {
  readStreamFrame,
  sessionIdOf,
  type AssistantStreamPayload,
  type Disposer,
  type FlockContext,
  type SessionSummary,
} from './services.ts'
import { registerFlockTools } from './tools.ts'
import {
  FlockWsClient,
  describeError,
  resolveFlockHttpUrl,
  resolveFlockWsUrl,
  type RpcRequestMessage,
  type RunState,
  type SessionRef,
} from './ws-client.ts'

/** Cordis plugin name. */
export const name = 'dsh-plugin-flock'

/** Host services required by this plugin. */
export const inject = ['sessionController', 'sessions', 'workspaceRegistry', 'tools'] as const

export interface FlockPluginConfig {
  readonly wsUrl?: string
  readonly httpUrl?: string
  readonly peerId?: string
  readonly authToken?: string
  readonly initialBackoffMs?: number
  readonly maxBackoffMs?: number
}

export interface FlockInternals {
  readonly fetchImpl?: typeof fetch
  readonly onLog?: (message: string) => void
}

interface TurnState {
  started: boolean
  buffer: string
}

interface SessionMetadata {
  title?: string
  workspacePath?: string
  summary?: string
  runState: RunState
}

function normalizeRunState(raw: unknown): RunState | undefined {
  if (typeof raw !== 'string') return undefined
  switch (raw.toLowerCase()) {
    case 'idle':
      return 'idle'
    case 'busy':
      return 'busy'
    case 'waiting_approval':
    case 'waitingapproval':
      return 'waiting_approval'
    case 'offline':
      return 'offline'
    default:
      return undefined
  }
}

function asRecord(value: unknown): Record<string, unknown> {
  if (typeof value === 'object' && value !== null) {
    return value as Record<string, unknown>
  }
  return {}
}

function optionalString(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim().length > 0 ? value.trim() : undefined
}

export class FlockRuntime {
  readonly #ctx: FlockContext
  readonly #peerId: string
  readonly #wsClient: FlockWsClient
  readonly #httpUrl: string
  readonly #authToken?: string
  readonly #fetchImpl?: typeof fetch
  readonly #onLog?: (message: string) => void
  readonly #turns = new Map<string, TurnState>()
  readonly #sessionMeta = new Map<string, SessionMetadata>()
  readonly #sessionRoomHints = new Map<string, { roomId?: string; messageId?: string }>()

  constructor(
    ctx: FlockContext,
    config: FlockPluginConfig = {},
    internals: FlockInternals = {},
  ) {
    this.#ctx = ctx
    this.#peerId = config.peerId ?? 'dsh'
    this.#httpUrl = resolveFlockHttpUrl(config.httpUrl)
    this.#authToken = config.authToken
    this.#fetchImpl = internals.fetchImpl
    this.#onLog = internals.onLog

    this.#wsClient = new FlockWsClient({
      url: resolveFlockWsUrl(config.wsUrl),
      peerId: this.#peerId,
      authToken: this.#authToken,
      initialBackoffMs: config.initialBackoffMs,
      maxBackoffMs: config.maxBackoffMs,
      onLog: this.#onLog,
      onConnected: async () => {
        await this.publishSessionsSnapshot()
      },
      onRpcRequest: async (req) => await this.handleRpcRequest(req),
    })
  }

  get wsClient(): FlockWsClient {
    return this.#wsClient
  }

  start(): void {
    this.#wsClient.start()
  }

  stop(): void {
    this.#wsClient.stop()
    this.#turns.clear()
  }

  registerTools(): Disposer {
    return registerFlockTools(this.#ctx.tools, {
      httpUrl: this.#httpUrl,
      peerId: this.#peerId,
      authToken: this.#authToken,
      fetchImpl: this.#fetchImpl,
      onLog: this.#onLog,
    })
  }

  async listSessions(): Promise<SessionRef[]> {
    const raw = await this.#ctx.sessionController.list({}, new AbortController().signal)
    const items: readonly SessionSummary[] = Array.isArray(raw)
      ? raw
      : typeof raw === 'object' && raw !== null && 'items' in raw && Array.isArray(raw.items)
        ? raw.items
        : []

    const archived = new Set(this.#ctx.workspaceRegistry?.archivedSessionIds ?? [])
    const result: SessionRef[] = []

    for (const item of items) {
      if (!item || typeof item.sessionId !== 'string' || !item.sessionId) continue
      if (archived.has(item.sessionId)) continue

      const liveHeader = this.#ctx.sessions.get(item.sessionId)?.header
      const tracked = this.#sessionMeta.get(item.sessionId)

      const workspacePath =
        optionalString(item.workspacePath) ??
        optionalString(item.cwd) ??
        optionalString(liveHeader?.cwd) ??
        tracked?.workspacePath

      const title =
        optionalString(item.title) ?? optionalString(liveHeader?.title) ?? tracked?.title

      const summary = optionalString(item.summary) ?? tracked?.summary
      const runState =
        tracked?.runState ?? normalizeRunState(item.runState) ?? ('idle' as const)

      result.push({
        peer_id: this.#peerId,
        session_id: item.sessionId,
        ...(title !== undefined ? { title } : {}),
        ...(workspacePath !== undefined ? { workspace_path: workspacePath } : {}),
        run_state: runState,
        updated_at: typeof item.updatedAt === 'number' ? item.updatedAt : Date.now(),
        ...(summary !== undefined ? { summary } : {}),
      })
    }

    return result
  }

  async publishSessionsSnapshot(): Promise<void> {
    try {
      const sessions = await this.listSessions()
      this.#wsClient.send({
        type: 'sessions_snapshot',
        peer_id: this.#peerId,
        sessions,
      })
    } catch (error) {
      this.#onLog?.(`publishSessionsSnapshot failed: ${describeError(error)}`)
    }
  }

  async handleRpcRequest(req: RpcRequestMessage): Promise<unknown> {
    const params = asRecord(req.params)

    switch (req.method) {
      case 'list_sessions': {
        return await this.listSessions()
      }

      case 'create_session': {
        return await this.#createSession(params)
      }

      case 'inject_prompt': {
        return await this.#injectPrompt(params)
      }

      case 'cancel_session': {
        return await this.#cancelSession(params)
      }

      default:
        throw new Error(`Unsupported RPC method: ${req.method}`)
    }
  }

  async #createSession(params: Record<string, unknown>): Promise<SessionRef> {
    const requestedSessionId =
      optionalString(params.session_id) ?? optionalString(params.sessionId)
    const explicitWorkspaceId =
      optionalString(params.workspace_id) ?? optionalString(params.workspaceId)
    const cwd = optionalString(params.cwd) ?? optionalString(params.workspace_path)
    const title = optionalString(params.title)

    let resolvedWorkspaceId = explicitWorkspaceId
    let resolvedWorkspacePath = cwd

    if (resolvedWorkspaceId === undefined && cwd !== undefined && this.#ctx.workspaceRegistry !== undefined) {
      const existing = await this.#ctx.workspaceRegistry.resolveByPath(cwd)
      const workspace = existing ?? (await this.#ctx.workspaceRegistry.create(cwd))
      resolvedWorkspaceId = workspace.id
      resolvedWorkspacePath = workspace.path
      if (title !== undefined && workspace.title !== title) {
        await workspace.setTitle(title)
      }
    }

    // CRITICAL INVARIANT: sessionController.create accepts `workspaceId` OR `cwd`, NEVER both!
    // Also NEVER pass or call `selectModel`.
    const createRequest: {
      readonly sessionId?: string
      readonly workspaceId?: string
      readonly cwd?: string
    } =
      resolvedWorkspaceId !== undefined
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
            }

    const created = await this.#ctx.sessionController.create(createRequest)
    const header = this.#ctx.sessions.get(created.sessionId)?.header
    const finalWorkspacePath = resolvedWorkspacePath ?? optionalString(header?.cwd)
    const finalTitle = title ?? optionalString(header?.title)

    this.#sessionMeta.set(created.sessionId, {
      runState: 'idle',
      ...(finalTitle !== undefined ? { title: finalTitle } : {}),
      ...(finalWorkspacePath !== undefined ? { workspacePath: finalWorkspacePath } : {}),
    })

    const sessionRef: SessionRef = {
      peer_id: this.#peerId,
      session_id: created.sessionId,
      ...(finalTitle !== undefined ? { title: finalTitle } : {}),
      ...(finalWorkspacePath !== undefined ? { workspace_path: finalWorkspacePath } : {}),
      run_state: 'idle',
      updated_at: Date.now(),
    }

    this.#emitSessionState(created.sessionId, 'idle')
    return sessionRef
  }

  async #injectPrompt(params: Record<string, unknown>): Promise<{
    accepted: true
    session_id: string
    request_id: string
  }> {
    const sessionId =
      optionalString(params.session_id) ?? optionalString(params.sessionId)
    if (sessionId === undefined) {
      throw new Error('inject_prompt requires session_id')
    }

    const text =
      typeof params.text === 'string'
        ? params.text
        : typeof params.content === 'string'
          ? params.content
          : ''
    if (!text) {
      throw new Error('inject_prompt requires non-empty text')
    }

    const requestId =
      optionalString(params.request_id) ??
      optionalString(params.requestId) ??
      `flock-${randomUUID()}`
    const roomId = optionalString(params.room_id) ?? optionalString(params.roomId)
    const messageId = optionalString(params.message_id) ?? optionalString(params.messageId)

    if (roomId !== undefined || messageId !== undefined) {
      this.#sessionRoomHints.set(sessionId, { roomId, messageId })
    }

    // ALWAYS use mode: 'queue' so we NEVER interrupt an in-flight DSH turn.
    await this.#ctx.sessionController.prompt(
      {
        requestId,
        sessionId,
        mode: 'queue',
        content: [{ type: 'text', text }],
      },
      new AbortController().signal,
    )

    return {
      accepted: true,
      session_id: sessionId,
      request_id: requestId,
    }
  }

  async #cancelSession(params: Record<string, unknown>): Promise<{
    cancelled: true
    session_id: string
  }> {
    const sessionId =
      optionalString(params.session_id) ?? optionalString(params.sessionId)
    if (sessionId === undefined) {
      throw new Error('cancel_session requires session_id')
    }

    await this.#ctx.sessionController.cancel({ sessionId })
    this.#turns.delete(sessionId)
    this.#sessionRoomHints.delete(sessionId)
    this.#emitSessionState(sessionId, 'idle')
    return { cancelled: true, session_id: sessionId }
  }

  onAssistantFrame(payload: AssistantStreamPayload): void {
    const parsed = readStreamFrame(payload)
    const sessionId = parsed.sessionId
    if (sessionId === undefined) return

    let turn = this.#turns.get(sessionId)

    if (parsed.started) {
      turn = { started: true, buffer: '' }
      this.#turns.set(sessionId, turn)
      this.#emitSessionState(sessionId, 'busy')
      return
    }

    if (parsed.text !== undefined) {
      if (turn === undefined) {
        turn = { started: true, buffer: '' }
        this.#turns.set(sessionId, turn)
        this.#emitSessionState(sessionId, 'busy')
      } else if (!turn.started) {
        turn.started = true
        this.#emitSessionState(sessionId, 'busy')
      }
      turn.buffer += parsed.text
      const hint = this.#sessionRoomHints.get(sessionId)
      this.#wsClient.send({
        type: 'stream_delta',
        peer_id: this.#peerId,
        session_id: sessionId,
        ...(hint?.roomId !== undefined ? { room_id: hint.roomId } : {}),
        ...(hint?.messageId !== undefined ? { message_id: hint.messageId } : {}),
        delta: parsed.text,
      })
      return
    }

    if (parsed.completed) {
      const content = turn?.buffer ?? ''
      const hint = this.#sessionRoomHints.get(sessionId)
      this.#turns.delete(sessionId)
      this.#sessionRoomHints.delete(sessionId)
      this.#wsClient.send({
        type: 'turn_completed',
        peer_id: this.#peerId,
        session_id: sessionId,
        ...(hint?.roomId !== undefined ? { room_id: hint.roomId } : {}),
        content,
      })
      this.#emitSessionState(sessionId, 'idle')
      return
    }

    // For `reasoning-delta`, `block-start`, `block-end`, `finish`, `usage`, etc.:
    // Mark busy if a turn started without an explicit `start` frame, but NEVER
    // emit reasoning text as stream_delta and NEVER flush on `finish` or `block-end`.
    if (parsed.chunkType !== undefined && turn === undefined) {
      this.#turns.set(sessionId, { started: true, buffer: '' })
      this.#emitSessionState(sessionId, 'busy')
    }
  }

  approvalListener(): <T>(request: unknown, next: () => Promise<T>) => Promise<T> {
    return async (request, next) => {
      const record = asRecord(request)
      const sessionId = sessionIdOf(record.agent)
      const toolName = optionalString(record.toolName)
      const detail =
        optionalString(record.displayReason) ??
        optionalString(record.reason) ??
        optionalString(record.command)
      const requestId = optionalString(record.requestId) ?? optionalString(record.id)

      const reason = `Approval required${toolName ? ` for ${toolName}` : ''}${detail ? `: ${detail}` : ''}`

      if (sessionId !== undefined) {
        this.#notifyApprovalBlocked(sessionId, reason, requestId)
      }

      try {
        const outcome = await next()
        if (sessionId !== undefined && this.#turns.has(sessionId)) {
          this.#emitSessionState(sessionId, 'busy')
        }
        return outcome
      } catch (error) {
        if (sessionId !== undefined) {
          this.#emitSessionState(sessionId, 'idle')
        }
        throw error
      }
    }
  }

  questionListener(): <T>(request: unknown, next: () => Promise<T>) => Promise<T> {
    return async (request, next) => {
      const record = asRecord(request)
      const sessionId = sessionIdOf(record.agent)
      const questions = Array.isArray(record.questions) ? record.questions : []
      const firstQuestion = questions.length > 0 ? asRecord(questions[0]) : undefined
      const promptText =
        optionalString(firstQuestion?.header) ??
        optionalString(firstQuestion?.question) ??
        optionalString(firstQuestion?.prompt)
      const requestId = optionalString(record.requestId) ?? optionalString(record.id)

      const reason = `User input required (${questions.length || 1} question${questions.length === 1 ? '' : 's'})${promptText ? `: ${promptText}` : ''}`

      if (sessionId !== undefined) {
        this.#notifyApprovalBlocked(sessionId, reason, requestId)
      }

      try {
        const outcome = await next()
        if (sessionId !== undefined && this.#turns.has(sessionId)) {
          this.#emitSessionState(sessionId, 'busy')
        }
        return outcome
      } catch (error) {
        if (sessionId !== undefined) {
          this.#emitSessionState(sessionId, 'idle')
        }
        throw error
      }
    }
  }

  #notifyApprovalBlocked(sessionId: string, reason: string, requestId?: string): void {
    this.#wsClient.send({
      type: 'approval_blocked',
      peer_id: this.#peerId,
      session_id: sessionId,
      reason,
      ...(requestId !== undefined ? { request_id: requestId } : {}),
    })
    this.#emitSessionState(sessionId, 'waiting_approval')
  }

  #emitSessionState(sessionId: string, runState: RunState): void {
    const header = this.#ctx.sessions.get(sessionId)?.header
    const prev = this.#sessionMeta.get(sessionId)
    const title = prev?.title ?? optionalString(header?.title)
    const workspacePath = prev?.workspacePath ?? optionalString(header?.cwd)
    const summary = prev?.summary

    this.#sessionMeta.set(sessionId, {
      runState,
      ...(title !== undefined ? { title } : {}),
      ...(workspacePath !== undefined ? { workspacePath } : {}),
      ...(summary !== undefined ? { summary } : {}),
    })

    this.#wsClient.send({
      type: 'session_state_changed',
      peer_id: this.#peerId,
      session_id: sessionId,
      run_state: runState,
      ...(title !== undefined ? { title } : {}),
      ...(workspacePath !== undefined ? { workspace_path: workspacePath } : {}),
      ...(summary !== undefined ? { summary } : {}),
    })
  }
}

/**
 * Cordis plugin entry point.
 */
export function apply(
  ctx: FlockContext,
  config: FlockPluginConfig = {},
  internals: FlockInternals = {},
): void {
  const runtime = new FlockRuntime(ctx, config, internals)
  ctx.provide('flockBridge', runtime)

  ctx.effect(() => {
    const detachStream = ctx.on(
      'agent/assistant-stream',
      (payload) => {
        runtime.onAssistantFrame(payload)
      },
      { global: true },
    )

    const detachApproval = ctx.on('approval/request', runtime.approvalListener(), {
      global: true,
      prepend: true,
    })

    const detachQuestions = ctx.on('user-questions/request', runtime.questionListener(), {
      global: true,
      prepend: true,
    })

    const detachTools = runtime.registerTools()
    runtime.start()

    return () => {
      try {
        if (typeof detachStream === 'function') detachStream()
        if (typeof detachApproval === 'function') detachApproval()
        if (typeof detachQuestions === 'function') detachQuestions()
        detachTools()
        runtime.stop()
      } catch (error) {
        internals.onLog?.(`teardown error: ${describeError(error)}`)
      }
    }
  })
}
