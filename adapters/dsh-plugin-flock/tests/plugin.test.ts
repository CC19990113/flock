/**
 * Unit & integration tests for `dsh-plugin-flock`.
 *
 * Uses Node's built-in `node:test` runner with a mock Cordis host context,
 * mock `sessionController` (with a `selectModel` trap to verify the
 * Zero-Interference Invariant), and real local HTTP + WebSocket servers.
 */

import assert from 'node:assert/strict'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { WebSocketServer, type WebSocket } from 'ws'

import { apply, inject, name, normalizeUnixSeconds, type FlockRuntime } from '../src/host.ts'
import { createFlockToolDefinitions } from '../src/tools.ts'
import {
  FlockWsClient,
  resolveFlockAuthToken,
  resolveFlockHttpUrl,
  resolveFlockWsUrl,
} from '../src/ws-client.ts'
import {
  readStreamFrame,
  sessionIdOf,
  type AssistantStreamPayload,
  type FlockContext,
  type SessionSummary,
  type ToolDefinition,
  type Workspace,
} from '../src/services.ts'

interface RegisteredListener {
  listener: (...args: unknown[]) => unknown
  options?: { readonly global?: boolean; readonly prepend?: boolean }
}

interface MockHostOptions {
  sessions?: SessionSummary[]
  archivedSessionIds?: string[]
  withoutWorkspaceRegistry?: boolean
  withoutRename?: boolean
  renameError?: Error
  onPrompt?: (req: Record<string, unknown>) => void | Promise<void>
  initialWorkspaces?: Array<{ id?: string; path: string; title: string }>
  sessionHeaders?: Record<
    string,
    { cwd?: string; title?: string; origin?: string; parentSession?: string; delegationDepth?: number }
  >
}

function createMockHost(opts: MockHostOptions = {}) {
  const listeners = new Map<string, RegisteredListener[]>()
  const effectTeardowns: Array<() => void> = []
  const registeredTools = new Map<string, { def: ToolDefinition; disposed: boolean }>()
  const provided = new Map<string, unknown>()

  const createCalls: Array<Record<string, unknown>> = []
  const renameCalls: Array<{ sessionId: string; title: string }> = []
  const promptCalls: Array<Record<string, unknown>> = []
  const cancelCalls: Array<{ sessionId: string }> = []
  const workspaceSetTitleCalls: Array<{ id: string; title: string }> = []
  let selectModelCalled = false
  let createdCounter = 0

  const workspaces = new Map<string, Workspace>()
  let workspaceCounter = 0

  const makeWorkspace = (path: string, initialTitle: string, explicitId?: string): Workspace => {
    workspaceCounter += 1
    const id = explicitId ?? `ws-${workspaceCounter}`
    let currentTitle = initialTitle
    return {
      id,
      path,
      get title() {
        return currentTitle
      },
      async setTitle(title: string) {
        workspaceSetTitleCalls.push({ id, title })
        currentTitle = title
      },
    }
  }

  for (const initWs of opts.initialWorkspaces ?? []) {
    workspaces.set(initWs.path, makeWorkspace(initWs.path, initWs.title, initWs.id))
  }

  const sessionController = {
    async create(req: Record<string, unknown>) {
      createCalls.push({ ...req })
      // Runtime guard for DSH's strict exclusivity invariant.
      if ('workspaceId' in req && 'cwd' in req) {
        throw new Error('sessionController.create received BOTH workspaceId and cwd!')
      }
      createdCounter += 1
      const sessionId =
        typeof req.sessionId === 'string' && req.sessionId
          ? req.sessionId
          : `session-created-${createdCounter}`
      return { sessionId }
    },
    ...(opts.withoutRename
      ? {}
      : {
          async rename(req: { sessionId: string; title: string }) {
            renameCalls.push({ ...req })
            if (opts.renameError) throw opts.renameError
            return { renamed: true }
          },
        }),
    async prompt(req: Record<string, unknown>, _signal: AbortSignal) {
      promptCalls.push({ ...req })
      if (opts.onPrompt) {
        await opts.onPrompt(req)
      }
      return { accepted: true as const }
    },
    async list(_req: object, _signal: AbortSignal) {
      return { items: opts.sessions ?? [] }
    },
    async cancel(req: { sessionId: string }) {
      cancelCalls.push(req)
      return { cancelled: true }
    },
    // Present on mock solely to prove Zero-Interference Invariant never calls it.
    async selectModel() {
      selectModelCalled = true
      throw new Error('Zero-Interference violation: selectModel must NEVER be called')
    },
  }

  const workspaceRegistry = opts.withoutWorkspaceRegistry
    ? undefined
    : {
        archivedSessionIds: opts.archivedSessionIds ?? [],
        async resolveByPath(path: string) {
          return workspaces.get(path)
        },
        async create(path: string) {
          const ws = makeWorkspace(path, path)
          workspaces.set(path, ws)
          return ws
        },
        get(id: string) {
          for (const ws of workspaces.values()) {
            if (ws.id === id) return ws
          }
          return undefined
        },
        list() {
          return [...workspaces.values()]
        },
      }

  const sessions = {
    get(id: string) {
      const header = opts.sessionHeaders?.[id]
      return header ? { header } : undefined
    },
  }

  const tools = {
    register(def: ToolDefinition) {
      const entry = { def, disposed: false }
      registeredTools.set(def.name, entry)
      return () => {
        entry.disposed = true
      }
    },
  }

  const ctx: FlockContext = {
    sessionController,
    sessions,
    ...(workspaceRegistry !== undefined ? { workspaceRegistry } : {}),
    tools,
    effect(fn) {
      const teardown = fn()
      if (typeof teardown === 'function') effectTeardowns.push(teardown)
    },
    get(key: string) {
      return provided.get(key)
    },
    provide(key: string, value: unknown) {
      provided.set(key, value)
    },
    on: ((
      eventName: string,
      listener: (...args: unknown[]) => unknown,
      options?: { readonly global?: boolean; readonly prepend?: boolean },
    ) => {
      const list = listeners.get(eventName) ?? []
      const entry = { listener, options }
      if (options?.prepend) {
        list.unshift(entry)
      } else {
        list.push(entry)
      }
      listeners.set(eventName, list)
      return () => {
        const current = listeners.get(eventName) ?? []
        listeners.set(
          eventName,
          current.filter((item) => item !== entry),
        )
      }
    }) as FlockContext['on'],
  }

  return {
    ctx,
    listeners,
    registeredTools,
    provided,
    createCalls,
    renameCalls,
    promptCalls,
    cancelCalls,
    workspaceSetTitleCalls,
    workspaces,
    get selectModelCalled() {
      return selectModelCalled
    },
    emitEvent(eventName: string, ...args: unknown[]) {
      for (const entry of listeners.get(eventName) ?? []) {
        entry.listener(...args)
      }
    },
    emitStream(payload: AssistantStreamPayload) {
      for (const entry of listeners.get('agent/assistant-stream') ?? []) {
        entry.listener(payload)
      }
    },
    async runWaterfall<T>(eventName: string, request: unknown, terminalNext: () => Promise<T>): Promise<T> {
      const chain = listeners.get(eventName) ?? []
      let idx = 0
      const dispatch = async (): Promise<T> => {
        if (idx >= chain.length) return await terminalNext()
        const current = chain[idx++]
        return (await current.listener(request, dispatch)) as T
      }
      return await dispatch()
    },
    disposeAll() {
      for (const fn of effectTeardowns) fn()
    },
  }
}

async function waitFor<T>(
  predicate: () => T | undefined | false,
  timeoutMs = 3_000,
  label = 'condition',
): Promise<T> {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    const val = predicate()
    if (val) return val
    await new Promise((r) => setTimeout(r, 15))
  }
  throw new Error(`Timed out waiting for ${label}`)
}

async function readBody(req: IncomingMessage): Promise<string> {
  const chunks: Buffer[] = []
  for await (const chunk of req) {
    chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk))
  }
  return Buffer.concat(chunks).toString('utf8')
}

async function startMockFlockServer(expectedToken?: string) {
  const receivedWs: Array<Record<string, unknown>> = []
  const sockets = new Set<WebSocket>()
  const httpRequests: Array<{
    method: string
    url: string
    body: unknown
    auth?: string
    headers: IncomingMessage['headers']
  }> = []
  const wsAuthHeaders: Array<string | undefined> = []

  const httpServer = createServer(async (req: IncomingMessage, res: ServerResponse) => {
    const rawBody = await readBody(req)
    const parsedBody = rawBody ? JSON.parse(rawBody) : null
    const auth = req.headers.authorization
    httpRequests.push({
      method: req.method ?? 'GET',
      url: req.url ?? '/',
      body: parsedBody,
      auth,
      headers: req.headers,
    })

    if (expectedToken && auth !== `Bearer ${expectedToken}`) {
      res.statusCode = 401
      res.setHeader('content-type', 'application/json')
      res.end(JSON.stringify({ error: 'unauthorized' }))
      return
    }

    res.setHeader('content-type', 'application/json')

    if (req.method === 'GET' && req.url === '/api/v1/status') {
      res.end(
        JSON.stringify({
          paused: false,
          uptime_secs: 42,
          peers_online: 2,
          queued_deliveries: 0,
          peers: [
            { id: 'antigravity', display_name: 'Antigravity', online: true },
            { id: 'dsh', display_name: 'DSH Desktop', online: true },
          ],
        }),
      )
      return
    }

    if (req.method === 'GET' && req.url?.startsWith('/api/v1/peers/antigravity/sessions')) {
      res.end(
        JSON.stringify({
          peer_id: 'antigravity',
          sessions: [{ peer_id: 'antigravity', session_id: 'conv-1', run_state: 'idle', updated_at: 100 }],
        }),
      )
      return
    }

    if (req.method === 'POST' && req.url === '/api/v1/sessiongraph/query') {
      res.end(
        JSON.stringify({
          operation: (parsedBody as Record<string, unknown> | null)?.operation ?? 'search',
          hits: [
            {
              sessionId: 'dsh-sess-1',
              source: 'dsh',
              workspace: '/Users/admin/www/flock',
              time: 123456,
              kind: 'user',
              seq: 1,
              snippet: '中文检索测试',
              length: 6,
            },
          ],
          total: 1,
          truncated: false,
        }),
      )
      return
    }

    if (req.method === 'POST' && (req.url === '/api/v1/messages' || req.url === '/api/v1/rooms/room-9/messages')) {
      const roomId = req.url === '/api/v1/rooms/room-9/messages' ? 'room-9' : 'room-auto-1'
      res.end(
        JSON.stringify({
          message_id: 'msg-123',
          room_id: roomId,
          deliveries: [{ id: 'del-1', target_peer: 'antigravity', status: 'queued' }],
        }),
      )
      return
    }

    if (req.method === 'POST' && req.url === '/api/v1/goals') {
      res.end(
        JSON.stringify({
          goal: {
            id: 'goal-1',
            title: (parsedBody as Record<string, unknown> | null)?.title ?? 'Goal',
            status: 'active',
            room_id: 'room-goal-1',
            origin_peer: 'dsh',
          },
          tasks: [{ id: 'gtask-1', key: 't1', status: 'pending' }],
          recent_events: [],
        }),
      )
      return
    }

    if (req.method === 'GET' && req.url === '/api/v1/goals/goal-1') {
      res.end(
        JSON.stringify({
          goal: { id: 'goal-1', title: 'Goal', status: 'active', room_id: 'room-goal-1' },
          tasks: [{ id: 'gtask-1', key: 't1', status: 'running' }],
          recent_events: [],
        }),
      )
      return
    }

    if (req.method === 'POST' && req.url === '/api/v1/goals/tasks/gtask-1/report') {
      res.end(
        JSON.stringify({
          goal: { id: 'goal-1', title: 'Goal', status: 'completed', room_id: 'room-goal-1' },
          tasks: [{ id: 'gtask-1', key: 't1', status: 'done' }],
          recent_events: [],
        }),
      )
      return
    }

    if (req.method === 'POST' && req.url === '/api/v1/goals/goal-1/control') {
      res.end(
        JSON.stringify({
          goal: { id: 'goal-1', title: 'Goal', status: 'paused', room_id: 'room-goal-1' },
          tasks: [{ id: 'gtask-1', key: 't1', status: 'pending' }],
          recent_events: [],
        }),
      )
      return
    }

    if (req.method === 'GET' && req.url?.startsWith('/api/v1/goals/goal-1/wait')) {
      res.end(
        JSON.stringify({
          goal_id: 'goal-1',
          room_id: 'room-goal-1',
          timed_out: false,
          messages: [
            {
              room_id: 'room-goal-1',
              message_id: 'mg-2',
              from_peer: 'flock-goal',
              content: '[flock-goal:completed] Goal done',
              created_at: 4,
            },
          ],
          goal: { goal: { id: 'goal-1', status: 'completed' } },
        }),
      )
      return
    }

    if (req.method === 'GET' && req.url?.startsWith('/api/v1/rooms/room-9/wait')) {
      res.end(
        JSON.stringify({
          room_id: 'room-9',
          timed_out: false,
          messages: [
            {
              room_id: 'room-9',
              message_id: 'm2',
              from_peer: 'claude',
              from_session: 'cl-1',
              content: 'Reply via long-poll',
              reply_to: 'm1',
              created_at: 3,
            },
          ],
        }),
      )
      return
    }

    if (req.method === 'GET' && req.url?.startsWith('/api/v1/rooms/room-9/messages')) {
      res.end(
        JSON.stringify({
          room: { id: 'room-9', title: 'Test Room', created_at: 1, updated_at: 2 },
          messages: [{ id: 'm1', room_id: 'room-9', from_peer: 'dsh', content: 'hi', created_at: 2 }],
        }),
      )
      return
    }

    if (req.method === 'POST' && req.url === '/api/v1/mcp/tools/list') {
      res.end(
        JSON.stringify({
          peer: req.headers['x-flock-peer'] ?? null,
          servers: [
            {
              id: 'context7',
              tools: [{ name: 'query-docs', description: 'Query library docs' }],
            },
          ],
        }),
      )
      return
    }

    if (req.method === 'POST' && req.url === '/api/v1/mcp/tools/schema') {
      const body = (parsedBody as Record<string, unknown> | null) ?? {}
      res.end(
        JSON.stringify({
          server: body.server,
          tool: body.tool,
          description: 'Query library docs',
          inputSchema: {
            type: 'object',
            properties: { query: { type: 'string' } },
            required: ['query'],
          },
        }),
      )
      return
    }

    if (req.method === 'POST' && req.url === '/api/v1/mcp/tools/call') {
      const body = (parsedBody as Record<string, unknown> | null) ?? {}
      res.end(
        JSON.stringify({
          server: body.server,
          tool: body.tool,
          isError: false,
          content: [{ type: 'text', text: 'ok' }],
          echoedArguments: body.arguments ?? null,
        }),
      )
      return
    }

    res.statusCode = 404
    res.end(JSON.stringify({ error: 'not found' }))
  })

  await new Promise<void>((resolve) => {
    httpServer.listen(0, '127.0.0.1', () => resolve())
  })
  const addr = httpServer.address()
  if (!addr || typeof addr === 'string') throw new Error('Expected TCP address')
  const port = addr.port

  const wss = new WebSocketServer({ server: httpServer, path: '/ws/adapter/dsh' })
  wss.on('connection', (ws, req) => {
    wsAuthHeaders.push(req.headers.authorization)
    if (expectedToken && req.headers.authorization !== `Bearer ${expectedToken}`) {
      ws.close(1008, 'unauthorized')
      return
    }
    sockets.add(ws)
    ws.on('message', (data) => {
      receivedWs.push(JSON.parse(data.toString()) as Record<string, unknown>)
    })
    ws.on('close', () => sockets.delete(ws))
  })

  async function sendRpc(id: string, method: string, params: Record<string, unknown> = {}) {
    const socket = [...sockets][0]
    assert.ok(socket, 'Expected connected adapter socket')
    const startIdx = receivedWs.length
    socket.send(JSON.stringify({ type: 'rpc_request', id, method, params }))
    return await waitFor(
      () =>
        receivedWs
          .slice(startIdx)
          .find((m) => m.type === 'rpc_response' && m.id === id),
      3_000,
      `rpc_response ${id}`,
    )
  }

  return {
    port,
    wsUrl: `ws://127.0.0.1:${port}/ws/adapter/dsh`,
    httpUrl: `http://127.0.0.1:${port}`,
    receivedWs,
    httpRequests,
    wsAuthHeaders,
    sockets,
    sendRpc,
    async close() {
      for (const ws of sockets) ws.terminate()
      await new Promise<void>((resolve) => wss.close(() => resolve()))
      await new Promise<void>((resolve) => httpServer.close(() => resolve()))
    },
  }
}

test('Cordis exports and Zero-Interference Invariant', () => {
  assert.equal(name, 'dsh-plugin-flock')
  assert.deepEqual([...inject], ['sessionController', 'sessions', 'workspaceRegistry', 'tools'])
})

test('connects with exponential backoff when flockd starts later, handles RPCs, streams, approvals, and tools', async () => {
  // Reserve an ephemeral port first by briefly binding and closing, or start server AFTER apply.
  // We start a placeholder server just to grab a free port, close it, call apply(), then start real server on that port.
  const probe = createServer()
  await new Promise<void>((r) => probe.listen(0, '127.0.0.1', () => r()))
  const probeAddr = probe.address()
  assert.ok(probeAddr && typeof probeAddr !== 'string')
  const freePort = probeAddr.port
  await new Promise<void>((r) => probe.close(() => r()))

  const host = createMockHost({
    sessions: [
      { sessionId: 'sess-active-1', title: 'Active Work', updatedAt: 1700000100, cwd: '/tmp/proj-a' },
      { sessionId: 'sess-archived-2', title: 'Old Archived', updatedAt: 1700000050, cwd: '/tmp/old' },
      { sessionId: 'sess-header-3', updatedAt: 1700000200 },
    ],
    archivedSessionIds: ['sess-archived-2'],
    sessionHeaders: {
      'sess-header-3': { cwd: '/tmp/proj-b', title: 'From Header' },
    },
  })

  // 1) Start plugin BEFORE flockd is listening — must NOT throw/crash.
  apply(host.ctx, {
    wsUrl: `ws://127.0.0.1:${freePort}/ws/adapter/dsh`,
    httpUrl: `http://127.0.0.1:${freePort}`,
    initialBackoffMs: 60,
    maxBackoffMs: 240,
  })

  const runtime = host.provided.get('flockBridge') as FlockRuntime
  assert.ok(runtime, 'Expected flockBridge runtime provided on ctx')

  // Let at least one failed connection attempt happen while server is down.
  await new Promise((r) => setTimeout(r, 90))
  assert.equal(runtime.wsClient.connected, false)

  // 2) Now start flockd mock server on a known port? Rebind mock server to freePort.
  const receivedWs: Array<Record<string, unknown>> = []
  const sockets = new Set<WebSocket>()
  const httpRequests: Array<{ method: string; url: string; body: unknown }> = []

  const httpServer = createServer(async (req, res) => {
    const rawBody = await readBody(req)
    const parsedBody = rawBody ? JSON.parse(rawBody) : null
    httpRequests.push({ method: req.method ?? 'GET', url: req.url ?? '/', body: parsedBody })
    res.setHeader('content-type', 'application/json')

    if (req.method === 'GET' && req.url === '/api/v1/status') {
      res.end(
        JSON.stringify({
          paused: false,
          peers: [{ id: 'antigravity', display_name: 'Antigravity', online: true }],
        }),
      )
      return
    }
    if (req.method === 'GET' && req.url?.startsWith('/api/v1/peers/antigravity/sessions')) {
      res.end(
        JSON.stringify({
          peer_id: 'antigravity',
          sessions: [{ peer_id: 'antigravity', session_id: 'conv-1', run_state: 'idle', updated_at: 100 }],
        }),
      )
      return
    }

    if (req.method === 'POST' && req.url === '/api/v1/sessiongraph/query') {
      res.end(
        JSON.stringify({
          operation: (parsedBody as Record<string, unknown> | null)?.operation ?? 'search',
          hits: [
            {
              sessionId: 'dsh-sess-1',
              source: 'dsh',
              workspace: '/Users/admin/www/flock',
              time: 123456,
              kind: 'user',
              seq: 1,
              snippet: '中文检索测试',
              length: 6,
            },
          ],
          total: 1,
          truncated: false,
        }),
      )
      return
    }
    if (req.method === 'POST' && (req.url === '/api/v1/messages' || req.url === '/api/v1/rooms/room-9/messages')) {
      res.end(
        JSON.stringify({
          message_id: 'msg-123',
          room_id: req.url === '/api/v1/rooms/room-9/messages' ? 'room-9' : 'room-auto',
          deliveries: [{ id: 'del-1', target_peer: 'antigravity', status: 'queued' }],
        }),
      )
      return
    }
    if (req.method === 'POST' && req.url === '/api/v1/goals') {
      res.end(
        JSON.stringify({
          goal: {
            id: 'goal-1',
            title: (parsedBody as Record<string, unknown> | null)?.title ?? 'Goal',
            status: 'active',
            room_id: 'room-goal-1',
            origin_peer: 'dsh',
          },
          tasks: [{ id: 'gtask-1', key: 't1', status: 'pending' }],
          recent_events: [],
        }),
      )
      return
    }

    if (req.method === 'GET' && req.url === '/api/v1/goals/goal-1') {
      res.end(
        JSON.stringify({
          goal: { id: 'goal-1', title: 'Goal', status: 'active', room_id: 'room-goal-1' },
          tasks: [{ id: 'gtask-1', key: 't1', status: 'running' }],
          recent_events: [],
        }),
      )
      return
    }

    if (req.method === 'POST' && req.url === '/api/v1/goals/tasks/gtask-1/report') {
      res.end(
        JSON.stringify({
          goal: { id: 'goal-1', title: 'Goal', status: 'completed', room_id: 'room-goal-1' },
          tasks: [{ id: 'gtask-1', key: 't1', status: 'done' }],
          recent_events: [],
        }),
      )
      return
    }

    if (req.method === 'POST' && req.url === '/api/v1/goals/goal-1/control') {
      res.end(
        JSON.stringify({
          goal: { id: 'goal-1', title: 'Goal', status: 'paused', room_id: 'room-goal-1' },
          tasks: [{ id: 'gtask-1', key: 't1', status: 'pending' }],
          recent_events: [],
        }),
      )
      return
    }

    if (req.method === 'GET' && req.url?.startsWith('/api/v1/goals/goal-1/wait')) {
      res.end(
        JSON.stringify({
          goal_id: 'goal-1',
          room_id: 'room-goal-1',
          timed_out: false,
          messages: [
            {
              room_id: 'room-goal-1',
              message_id: 'mg-2',
              from_peer: 'flock-goal',
              content: '[flock-goal:completed] Goal done',
              created_at: 4,
            },
          ],
          goal: { goal: { id: 'goal-1', status: 'completed' } },
        }),
      )
      return
    }

    if (req.method === 'GET' && req.url?.startsWith('/api/v1/rooms/room-9/wait')) {
      res.end(
        JSON.stringify({
          room_id: 'room-9',
          timed_out: false,
          messages: [
            {
              room_id: 'room-9',
              message_id: 'm2',
              from_peer: 'claude',
              from_session: 'cl-1',
              content: 'Reply via long-poll',
              reply_to: 'm1',
              created_at: 3,
            },
          ],
        }),
      )
      return
    }

    if (req.method === 'GET' && req.url?.startsWith('/api/v1/rooms/room-9/messages')) {
      res.end(
        JSON.stringify({
          room: { id: 'room-9', title: 'Test Room', created_at: 1, updated_at: 2 },
          messages: [{ id: 'm1', room_id: 'room-9', from_peer: 'dsh', content: 'hi', created_at: 2 }],
        }),
      )
      return
    }
    res.statusCode = 404
    res.end('{}')
  })

  await new Promise<void>((r) => httpServer.listen(freePort, '127.0.0.1', () => r()))
  const wss = new WebSocketServer({ server: httpServer, path: '/ws/adapter/dsh' })
  wss.on('connection', (ws) => {
    sockets.add(ws)
    ws.on('message', (d) => receivedWs.push(JSON.parse(d.toString()) as Record<string, unknown>))
    ws.on('close', () => sockets.delete(ws))
  })

  const sendRpc = async (id: string, method: string, params: Record<string, unknown> = {}) => {
    const socket = [...sockets][0]
    assert.ok(socket)
    const idx = receivedWs.length
    socket.send(JSON.stringify({ type: 'rpc_request', id, method, params }))
    return await waitFor(
      () => receivedWs.slice(idx).find((m) => m.type === 'rpc_response' && m.id === id),
      3_000,
      `rpc_response ${id}`,
    )
  }

  try {
    // Wait for reconnect + hello + initial sessions_snapshot.
    await waitFor(
      () =>
        receivedWs.some((m) => m.type === 'hello' && m.peer_id === 'dsh') &&
        receivedWs.some((m) => m.type === 'sessions_snapshot'),
      3_000,
      'hello and sessions_snapshot after delayed server start',
    )

    // 3) RPC: list_sessions filters archived sessions and enriches from sessions.get().header
    const listResp = await sendRpc('rpc-1', 'list_sessions', {})
    assert.equal(listResp.ok, true)
    const listed = listResp.result as Array<Record<string, unknown>>
    assert.equal(listed.length, 2)
    assert.equal(listed.some((s) => s.session_id === 'sess-archived-2'), false)
    assert.deepEqual(
      listed.find((s) => s.session_id === 'sess-header-3'),
      {
        peer_id: 'dsh',
        session_id: 'sess-header-3',
        title: 'From Header',
        workspace_path: '/tmp/proj-b',
        run_state: 'idle',
        updated_at: 1700000200,
      },
    )

    // 4) RPC: create_session with cwd resolves/creates workspace and passes ONLY workspaceId (never cwd!)
    const createResp = await sendRpc('rpc-2', 'create_session', {
      cwd: '/tmp/new-project',
      title: 'Flock Task',
    })
    assert.equal(createResp.ok, true)
    assert.equal(host.createCalls.length, 1)
    assert.equal(host.createCalls[0].workspaceId, 'ws-1')
    assert.equal('cwd' in host.createCalls[0], false)

    // 5) RPC: inject_prompt always uses mode: 'queue'
    const injectResp = await sendRpc('rpc-3', 'inject_prompt', {
      session_id: 'sess-active-1',
      text: 'Please review crates/flock-hub',
      request_id: 'req-42',
      room_id: 'room-9',
    })
    assert.equal(injectResp.ok, true)
    assert.equal(host.promptCalls.length, 1)
    assert.equal(host.promptCalls[0].mode, 'queue')
    assert.equal(host.promptCalls[0].sessionId, 'sess-active-1')
    assert.deepEqual(host.promptCalls[0].content, [
      { type: 'text', text: 'Please review crates/flock-hub' },
    ])

    // 6) assistant-stream: { global: true }, forwards thinking/tool/text deltas with room_id, flushes text ONLY on `end` (not `finish`/`block-end`)
    const streamReg = host.listeners.get('agent/assistant-stream')?.[0]
    assert.equal(streamReg?.options?.global, true)

    const beforeStream = receivedWs.length
    host.emitStream({ agent: { session: { id: 'sess-active-1' } }, frame: { type: 'start' } })
    host.emitStream({
      agent: { session: { id: 'sess-active-1' } },
      frame: { type: 'chunk', chunk: { type: 'reasoning-delta', text: 'internal thoughts' } },
    })
    host.emitStream({
      agent: { session: { id: 'sess-active-1' } },
      frame: {
        type: 'chunk',
        chunk: {
          type: 'tool-call',
          toolCallId: 'call-1',
          toolName: 'read_file',
          arguments: { path: 'Cargo.toml' },
        },
      },
    })
    host.emitStream({
      agent: { session: { id: 'sess-active-1' } },
      frame: {
        type: 'chunk',
        chunk: {
          type: 'tool-result',
          toolCallId: 'call-1',
          output: [{ type: 'text', text: '[package]\nname = "flock"' }],
        },
      },
    })
    host.emitStream({
      agent: { session: { id: 'sess-active-1' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'Hello ' } },
    })
    host.emitStream({
      agent: { session: { id: 'sess-active-1' } },
      frame: { type: 'chunk', chunk: { type: 'block-end' } },
    })
    host.emitStream({
      agent: { session: { id: 'sess-active-1' } },
      frame: { type: 'chunk', chunk: { type: 'finish' } },
    })
    host.emitStream({
      agent: { session: { id: 'sess-active-1' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'Flock!' } },
    })

    // Ensure finish/block-end did NOT trigger turn_completed yet.
    await new Promise((r) => setTimeout(r, 40))
    const midEvents = receivedWs.slice(beforeStream)
    assert.equal(midEvents.some((m) => m.type === 'turn_completed'), false)

    // 7) approval/request & user-questions/request during active Flock turn emit approval_blocked with room_id and call next()
    const approvalReg = host.listeners.get('approval/request')?.[0]
    assert.equal(approvalReg?.options?.global, true)
    assert.equal(approvalReg?.options?.prepend, true)

    const beforeApproval = receivedWs.length
    let desktopApprovalCalled = false
    const approvalResult = await host.runWaterfall(
      'approval/request',
      {
        agent: { session: { id: 'sess-active-1' } },
        toolName: 'bash',
        reason: 'Run cargo test',
        requestId: 'apr-1',
      },
      async () => {
        desktopApprovalCalled = true
        return { decision: 'allow' }
      },
    )
    assert.equal(desktopApprovalCalled, true)
    assert.deepEqual(approvalResult, { decision: 'allow' })
    await waitFor(
      () =>
        receivedWs
          .slice(beforeApproval)
          .find((m) => m.type === 'approval_blocked' && m.request_id === 'apr-1'),
      2_000,
      'approval_blocked event',
    )
    const approvalMsg = receivedWs
      .slice(beforeApproval)
      .find((m) => m.type === 'approval_blocked' && m.request_id === 'apr-1')
    assert.equal(approvalMsg?.room_id, 'room-9')
    assert.equal(
      receivedWs
        .slice(beforeApproval)
        .some((m) => m.type === 'session_state_changed' && m.run_state === 'waiting_approval'),
      true,
    )

    let desktopQuestionsCalled = false
    const questionResult = await host.runWaterfall(
      'user-questions/request',
      {
        agent: { session: { id: 'sess-active-1' } },
        questions: [{ header: 'Confirm deploy', question: 'Proceed?' }],
        requestId: 'q-1',
      },
      async () => {
        desktopQuestionsCalled = true
        return { answers: ['yes'] }
      },
    )
    assert.equal(desktopQuestionsCalled, true)
    assert.deepEqual(questionResult, { answers: ['yes'] })
    await waitFor(
      () =>
        receivedWs
          .slice(beforeApproval)
          .find((m) => m.type === 'approval_blocked' && m.request_id === 'q-1'),
      2_000,
      'question approval_blocked event',
    )

    // Now send `end` frame -> flushes full text-delta buffer + transitions to Idle.
    host.emitStream({ agent: { session: { id: 'sess-active-1' } }, frame: { type: 'end' } })
    await waitFor(
      () =>
        receivedWs
          .slice(beforeStream)
          .find((m) => m.type === 'turn_completed' && m.session_id === 'sess-active-1'),
      2_000,
      'turn_completed on end frame',
    )

    const streamEvents = receivedWs.slice(beforeStream)
    assert.equal(
      streamEvents.some(
        (m) => m.type === 'session_state_changed' && m.session_id === 'sess-active-1' && m.run_state === 'busy',
      ),
      true,
    )
    const thinkingDeltas = streamEvents
      .filter((m) => m.type === 'stream_delta' && m.kind === 'thinking')
      .map((m) => m.delta)
    assert.deepEqual(thinkingDeltas, ['internal thoughts'])
    const toolCalls = streamEvents.filter((m) => m.type === 'stream_delta' && m.kind === 'tool_call')
    assert.equal(toolCalls.length, 1)
    assert.equal(toolCalls[0].tool_name, 'read_file')
    assert.equal(toolCalls[0].call_id, 'call-1')
    assert.equal(toolCalls[0].room_id, 'room-9')
    const toolResults = streamEvents.filter((m) => m.type === 'stream_delta' && m.kind === 'tool_result')
    assert.equal(toolResults.length, 1)
    assert.equal(toolResults[0].tool_name, 'read_file')
    assert.equal(toolResults[0].tool_output, '[package]\nname = "flock"')
    const textDeltas = streamEvents
      .filter((m) => m.type === 'stream_delta' && m.kind === 'text')
      .map((m) => m.delta)
    assert.deepEqual(textDeltas, ['Hello ', 'Flock!'])
    const completed = streamEvents.find((m) => m.type === 'turn_completed')
    assert.equal(completed?.content, 'Hello Flock!')
    assert.equal(completed?.room_id, 'room-9')
    assert.equal(
      streamEvents.some(
        (m) => m.type === 'session_state_changed' && m.session_id === 'sess-active-1' && m.run_state === 'idle',
      ),
      true,
    )

    // 8) RPC: cancel_session
    const cancelResp = await sendRpc('rpc-4', 'cancel_session', { session_id: 'sess-active-1' })
    assert.equal(cancelResp.ok, true)
    assert.deepEqual(host.cancelCalls, [{ sessionId: 'sess-active-1' }])

    // 9) Native DSH tools via ctx.tools.register
    assert.deepEqual([...host.registeredTools.keys()].sort(), [
      'flock_goal',
      'flock_list_sessions',
      'flock_mcp_call',
      'flock_mcp_list',
      'flock_mcp_schema',
      'flock_memory',
      'flock_room_history',
      'flock_roster',
      'flock_schedule',
      'flock_send',
      'flock_sessiongraph',
      'flock_wait_inbox',
      'flock_workspace',
      'flock_worktree',
    ])

    const rosterTool = host.registeredTools.get('flock_roster')!.def
    const rosterRes = (await rosterTool.execute({}, {})) as Record<string, unknown>
    assert.equal(rosterRes.global_paused, false)
    assert.equal((rosterRes.peers as unknown[]).length, 1)

    const listTool = host.registeredTools.get('flock_list_sessions')!.def
    const listToolRes = (await listTool.execute(
      { peer_id: 'antigravity' },
      {},
    )) as Record<string, unknown>
    assert.equal(listToolRes.peer_id, 'antigravity')
    assert.equal((listToolRes.sessions as unknown[]).length, 1)

    const sendTool = host.registeredTools.get('flock_send')!.def
    const sendRes = (await sendTool.execute(
      {
        targets: [{ peer_id: 'antigravity', session_strategy: { kind: 'auto' } }],
        content: 'Please check auth.rs',
      },
      { agent: { session: { id: 'dsh-origin-99' } } },
    )) as Record<string, unknown>
    assert.equal(sendRes.message_id, 'msg-123')
    assert.equal(sendRes.room_id, 'room-auto')
    const sentHttp = httpRequests.find((r) => r.url === '/api/v1/messages')
    assert.ok(sentHttp)
    assert.deepEqual((sentHttp.body as Record<string, unknown>).from_peer, 'dsh')
    assert.deepEqual((sentHttp.body as Record<string, unknown>).from_session, 'dsh-origin-99')

    const historyTool = host.registeredTools.get('flock_room_history')!.def
    const historyRes = (await historyTool.execute(
      { room_id: 'room-9', limit: 20 },
      {},
    )) as Record<string, unknown>
    assert.equal(historyRes.room_id, 'room-9')
    assert.equal((historyRes.messages as unknown[]).length, 1)

    // 10) Reconnect check: drop socket from server and verify client reconnects automatically
    const preDropCount = receivedWs.filter((m) => m.type === 'hello').length
    for (const s of sockets) s.close()
    await waitFor(
      () => receivedWs.filter((m) => m.type === 'hello').length > preDropCount,
      3_000,
      'reconnect hello after drop',
    )

    // Verify Zero-Interference Invariant
    assert.equal(host.selectModelCalled, false)
  } finally {
    host.disposeAll()
    for (const entry of host.registeredTools.values()) {
      assert.equal(entry.disposed, true)
    }
    for (const ws of sockets) ws.terminate()
    await new Promise<void>((r) => wss.close(() => r()))
    await new Promise<void>((r) => httpServer.close(() => r()))
  }
})

test('create_session reports the native workspace even when it differs from the requested path', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost({ sessionHeaders: { 'session-created-1': { cwd: '/project/actual' } } })
  apply(host.ctx, { wsUrl: server.wsUrl })
  try {
    await waitFor(() => server.receivedWs.some(m => m.type === 'hello'), 3000, 'hello')
    const created = await server.sendRpc('create', 'create_session', { cwd: '/project/selected' })
    assert.equal(created.ok, true)
    assert.equal((created.result as Record<string, unknown>).workspace_path, '/project/actual')
    await waitFor(() => server.receivedWs.some(m =>
      m.type === 'session_state_changed' && m.session_id === 'session-created-1' &&
      m.workspace_path === '/project/actual'), 2000, 'actual workspace registration')
    assert.equal(host.promptCalls.length, 0)
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('create_session falls back to cwd when workspaceRegistry is absent (never passes both)', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost({ withoutWorkspaceRegistry: true })

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
  })

  try {
    await waitFor(
      () => server.receivedWs.some((m) => m.type === 'hello'),
      3_000,
      'hello on fallback test',
    )

    const resp = await server.sendRpc('rpc-cwd-only', 'create_session', {
      cwd: '/tmp/ungrouped-dir',
    })
    assert.equal(resp.ok, true)
    assert.equal(host.createCalls.length, 1)
    assert.equal(host.createCalls[0].cwd, '/tmp/ungrouped-dir')
    assert.equal('workspaceId' in host.createCalls[0], false)
    assert.equal(host.selectModelCalled, false)
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('readStreamFrame extracts text, thinking, tool calls/results and marks completed only on end', () => {
  assert.deepEqual(
    readStreamFrame({ agent: { session: { id: 's1' } }, frame: { type: 'start' } }),
    { sessionId: 's1', started: true, frameShape: 'frame:type;type=start' },
  )
  assert.deepEqual(
    readStreamFrame({
      agent: { session: { id: 's1' } },
      frame: { type: 'chunk', chunk: { type: 'reasoning-delta', text: 'secret' } },
    }),
    { sessionId: 's1', chunkType: 'reasoning-delta', thinking: 'secret' },
  )
  assert.deepEqual(
    readStreamFrame({
      agent: { session: { id: 's1' } },
      frame: {
        type: 'chunk',
        chunk: { type: 'tool-call', toolCallId: 'c1', toolName: 'bash', input: { cmd: 'ls' } },
      },
    }),
    {
      sessionId: 's1',
      chunkType: 'tool-call',
      toolCall: { callId: 'c1', name: 'bash', input: '{"cmd":"ls"}' },
    },
  )
  assert.deepEqual(
    readStreamFrame({
      agent: { session: { id: 's1' } },
      frame: {
        type: 'chunk',
        chunk: { type: 'tool-input-delta', toolCallId: 'c1', delta: ' --all' },
      },
    }),
    {
      sessionId: 's1',
      chunkType: 'tool-input-delta',
      toolInputDelta: { callId: 'c1', delta: ' --all' },
    },
  )
  assert.deepEqual(
    readStreamFrame({
      agent: { session: { id: 's1' } },
      frame: {
        type: 'chunk',
        chunk: { type: 'tool-result', toolCallId: 'c1', output: 'ok', isError: false },
      },
    }),
    {
      sessionId: 's1',
      chunkType: 'tool-result',
      toolResult: { callId: 'c1', output: 'ok', isError: false },
    },
  )
  assert.deepEqual(
    readStreamFrame({
      agent: { session: { id: 's1' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'visible' } },
    }),
    { sessionId: 's1', chunkType: 'text-delta', text: 'visible' },
  )
  assert.deepEqual(
    readStreamFrame({
      agent: { session: { id: 's1' } },
      frame: { type: 'chunk', chunk: { type: 'block-end' } },
    }),
    { sessionId: 's1', chunkType: 'block-end' },
  )
  assert.deepEqual(
    readStreamFrame({
      agent: { session: { id: 's1' } },
      frame: { type: 'chunk', chunk: { type: 'finish' } },
    }),
    { sessionId: 's1', chunkType: 'finish' },
  )
  assert.deepEqual(
    readStreamFrame({ agent: { session: { id: 's1' } }, frame: { type: 'end' } }),
    { sessionId: 's1', completed: true },
  )
  assert.equal(sessionIdOf({ session: { id: 's1' } }), 's1')
  assert.equal(sessionIdOf(null), undefined)
})

test('handles RPC error cases, explicit workspaceId precedence, room-targeted flock_send, and approval rejection', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost()

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
  })

  try {
    await waitFor(
      () => server.receivedWs.some((m) => m.type === 'hello'),
      3_000,
      'hello on error/edge test',
    )

    // Explicit workspaceId must take precedence and NEVER pass cwd alongside it.
    const createResp = await server.sendRpc('rpc-explicit-ws', 'create_session', {
      workspaceId: 'ws-explicit',
      cwd: '/tmp/ignored-cwd',
    })
    assert.equal(createResp.ok, true)
    assert.equal(host.createCalls.length, 1)
    assert.equal(host.createCalls[0].workspaceId, 'ws-explicit')
    assert.equal('cwd' in host.createCalls[0], false)

    // Invalid inject_prompt & unknown method return rpc_response ok: false cleanly.
    const badInject = await server.sendRpc('rpc-bad-inject', 'inject_prompt', {
      session_id: '',
      text: 'hi',
    })
    assert.equal(badInject.ok, false)
    assert.match(String(badInject.error), /session_id/)

    const badMethod = await server.sendRpc('rpc-bad-method', 'unknown_method', {})
    assert.equal(badMethod.ok, false)
    assert.match(String(badMethod.error), /Unsupported RPC method/)

    // Approval rejection via next() propagates error and resets state to idle.
    const beforeReject = server.receivedWs.length
    await assert.rejects(
      () =>
        host.runWaterfall(
          'approval/request',
          { agent: { session: { id: 's-reject' } }, toolName: 'write_file', requestId: 'apr-rej' },
          async () => {
            throw new Error('User cancelled on desktop')
          },
        ),
      /User cancelled on desktop/,
    )
    await waitFor(
      () =>
        server.receivedWs
          .slice(beforeReject)
          .find((m) => m.type === 'session_state_changed' && m.session_id === 's-reject' && m.run_state === 'idle'),
      2_000,
      'idle reset after approval rejection',
    )

    // Room-targeted flock_send hits /api/v1/rooms/room-9/messages.
    const sendTool = host.registeredTools.get('flock_send')!.def
    const res = (await sendTool.execute(
      {
        room_id: 'room-9',
        targets: [{ peer_id: 'antigravity', session_strategy: { kind: 'existing', session_id: 'conv-1' } }],
        content: 'Follow-up in room-9',
      },
      { agent: { session: { id: 'dsh-sess-77' } } },
    )) as Record<string, unknown>
    assert.equal(res.room_id, 'room-9')
    assert.equal(
      server.httpRequests.some((r) => r.url === '/api/v1/rooms/room-9/messages'),
      true,
    )
    assert.equal(host.selectModelCalled, false)
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('attaches Bearer auth token from FLOCK_HOME/auth.token and supports sessiongraph + filtered list_sessions', async () => {
  const tmpHome = mkdtempSync(join(tmpdir(), 'flock-dsh-auth-'))
  const token = 'test-secret-token-64hex'
  writeFileSync(join(tmpHome, 'auth.token'), `${token}\n`, 'utf8')

  const prevFlockHome = process.env.FLOCK_HOME
  const prevAuthEnv = process.env.FLOCK_AUTH_TOKEN
  process.env.FLOCK_HOME = tmpHome
  delete process.env.FLOCK_AUTH_TOKEN

  const server = await startMockFlockServer(token)
  const host = createMockHost()

  try {
    assert.equal(resolveFlockAuthToken(), token)

    apply(host.ctx, {
      wsUrl: server.wsUrl,
      httpUrl: server.httpUrl,
      initialBackoffMs: 50,
    })

    await waitFor(
      () => server.receivedWs.some((m) => m.type === 'hello'),
      3_000,
      'authenticated hello',
    )
    assert.equal(server.wsAuthHeaders[0], `Bearer ${token}`)

    const listTool = host.registeredTools.get('flock_list_sessions')!.def
    await listTool.execute(
      { peer_id: 'antigravity', workspace_path: '/Users/admin/www/flock', query: 'auth', limit: 10 },
      {},
    )
    const listReq = server.httpRequests.find((r) =>
      r.url.startsWith('/api/v1/peers/antigravity/sessions?'),
    )
    assert.ok(listReq)
    assert.equal(listReq.auth, `Bearer ${token}`)
    assert.match(listReq.url, /workspace_path=%2FUsers%2Fadmin%2Fwww%2Fflock/)
    assert.match(listReq.url, /query=auth/)
    assert.match(listReq.url, /limit=10/)

    const sgTool = host.registeredTools.get('flock_sessiongraph')!.def
    const sgRes = (await sgTool.execute(
      { operation: 'search', query: '中文检索', source: 'dsh', limit: 5 },
      {},
    )) as Record<string, unknown>
    assert.equal(sgRes.operation, 'search')
    assert.equal(sgRes.total, 1)
    const sgReq = server.httpRequests.find((r) => r.url === '/api/v1/sessiongraph/query')
    assert.ok(sgReq)
    assert.equal(sgReq.auth, `Bearer ${token}`)
    assert.deepEqual(sgReq.body, {
      operation: 'search',
      query: '中文检索',
      source: 'dsh',
      limit: 5,
    })
  } finally {
    host.disposeAll()
    await server.close()
    if (prevFlockHome === undefined) delete process.env.FLOCK_HOME
    else process.env.FLOCK_HOME = prevFlockHome
    if (prevAuthEnv !== undefined) process.env.FLOCK_AUTH_TOKEN = prevAuthEnv
    rmSync(tmpHome, { recursive: true, force: true })
  }
})

test('supports target strategies (Auto / Existing / New { cwd }) and preserves zero-interference tool schemas', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost()

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
  })

  try {
    const rosterTool = host.registeredTools.get('flock_roster')!.def
    const listTool = host.registeredTools.get('flock_list_sessions')!.def
    const sendTool = host.registeredTools.get('flock_send')!.def

    const allPeers = [
      'antigravity',
      'dsh',
      'chatgpt',
      'claude',
      'grok',
      'codebuddy_cn',
      'zcode',
      'qoder',
      'kimi',
    ]
    const obsoleteCliPeers =
      /\b(?:workbuddy|workbuddy_ai|workbuddy_cli|workbuddy_ai_cli|codebuddy_cn_cli|codebuddy_cli|codebuddy)\b/i
    for (const peerName of allPeers) {
      assert.match(rosterTool.description, new RegExp(`\\b${peerName}\\b`, 'i'))
      assert.match(listTool.description, new RegExp(`\\b${peerName}\\b`, 'i'))
      assert.match(sendTool.description, new RegExp(`\\b${peerName}\\b`, 'i'))
    }
    const peerIdProp = listTool.parameters.properties.peer_id as { description: string }
    for (const peerName of allPeers) {
      assert.match(peerIdProp.description, new RegExp(`\\b${peerName}\\b`, 'i'))
    }
    for (const text of [
      rosterTool.description,
      listTool.description,
      sendTool.description,
      peerIdProp.description,
    ]) {
      assert.doesNotMatch(text, obsoleteCliPeers)
    }
    for (const tool of [rosterTool, listTool, sendTool]) {
      const schemaText = JSON.stringify(tool.parameters)
      assert.doesNotMatch(schemaText, /api[_-]?key|provider|model|preset/i)
    }

    await sendTool.execute(
      {
        targets: [
          { peer_id: 'antigravity', session_strategy: { type: 'Existing', session_id: 'agy-s1' } },
          {
            peer_id: 'antigravity',
            session_strategy: { type: 'New', title: 'Audit', cwd: '/Users/admin/www/flock' },
          },
          { peer_id: 'dsh', session_strategy: { kind: 'auto' } },
          { peer_id: 'dsh', session_strategy: { kind: 'new', cwd: '/tmp/ws' } },
        ],
        content: 'Cross-harness check',
        room_title: 'Cross-harness audit',
      },
      { agent: { session: { id: 'dsh-origin-multi' } } },
    )

    const sentReq = server.httpRequests.find((r) => r.url === '/api/v1/messages')
    assert.ok(sentReq)
    assert.equal((sentReq.body as Record<string, unknown>).room_title, 'Cross-harness audit')
    assert.deepEqual((sentReq.body as Record<string, unknown>).targets, [
      { peer_id: 'antigravity', session_strategy: { kind: 'existing', session_id: 'agy-s1' } },
      {
        peer_id: 'antigravity',
        session_strategy: { kind: 'new', title: 'Audit', cwd: '/Users/admin/www/flock' },
      },
      { peer_id: 'dsh', session_strategy: { kind: 'auto' } },
      { peer_id: 'dsh', session_strategy: { kind: 'new', cwd: '/tmp/ws' } },
    ])
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('filters non-Flock sessions and AgentTeam subagents while binding active turns on flock_send', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost({
    sessions: [
      { sessionId: 'main-local', title: 'Local Chat', updatedAt: 1000, runState: 'idle' },
      {
        sessionId: 'team-sub-1',
        title: 'Worker 1',
        updatedAt: 1001,
        runState: 'busy',
        origin: 'subagent',
        parentSession: 'main-local',
      },
      {
        sessionId: 'team-sub-2',
        title: 'Worker 2',
        updatedAt: 1002,
        runState: 'busy',
        parentSession: 'main-local',
      },
    ],
    sessionHeaders: {
      'team-sub-1': { origin: 'subagent', parentSession: 'main-local' },
    },
  })

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
  })

  try {
    const snap = await waitFor(
      () => server.receivedWs.find((m) => m.type === 'sessions_snapshot'),
      3_000,
      'initial sessions_snapshot',
    )
    assert.deepEqual(
      (snap.sessions as Array<{ session_id: string }>).map((s) => s.session_id),
      ['main-local'],
    )

    const beforeLocal = server.receivedWs.length

    // Subagent stream & approval emit ZERO events to Flock.
    host.emitStream({ agent: { session: { id: 'team-sub-1' } }, frame: { type: 'start' } })
    host.emitStream({
      agent: { session: { id: 'team-sub-1' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'subagent chatter' } },
    })
    host.emitStream({ agent: { session: { id: 'team-sub-1' } }, frame: { type: 'end' } })
    await host.runWaterfall(
      'approval/request',
      { agent: { session: { id: 'team-sub-1' } }, toolName: 'bash', requestId: 'sub-apr' },
      async () => ({ decision: 'allow' }),
    )

    // Non-Flock local session emits session_state_changed (for queue safety) but NO stream_delta / turn_completed / approval_blocked.
    host.emitStream({ agent: { session: { id: 'main-local' } }, frame: { type: 'start' } })
    host.emitStream({
      agent: { session: { id: 'main-local' } },
      frame: { type: 'chunk', chunk: { type: 'reasoning-delta', text: 'local secret' } },
    })
    host.emitStream({
      agent: { session: { id: 'main-local' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'local reply' } },
    })
    await host.runWaterfall(
      'approval/request',
      { agent: { session: { id: 'main-local' } }, toolName: 'bash', requestId: 'local-apr' },
      async () => ({ decision: 'allow' }),
    )

    await waitFor(
      () =>
        server.receivedWs
          .slice(beforeLocal)
          .find((m) => m.type === 'session_state_changed' && m.session_id === 'main-local' && m.run_state === 'waiting_approval'),
      2_000,
      'local waiting_approval state',
    )

    const localEvents = server.receivedWs.slice(beforeLocal)
    assert.equal(localEvents.some((m) => m.session_id === 'team-sub-1'), false)
    assert.equal(localEvents.some((m) => m.type === 'stream_delta'), false)
    assert.equal(localEvents.some((m) => m.type === 'turn_completed'), false)
    assert.equal(localEvents.some((m) => m.type === 'approval_blocked'), false)

    // Calling flock_send during an active turn binds subsequent frames of that turn to room_id.
    const sendTool = host.registeredTools.get('flock_send')!.def
    await sendTool.execute(
      {
        room_id: 'room-9',
        targets: [{ peer_id: 'antigravity', session_strategy: { kind: 'auto' } }],
        content: 'Check this',
      },
      { agent: { session: { id: 'main-local' } } },
    )

    const beforeBound = server.receivedWs.length
    host.emitStream({
      agent: { session: { id: 'main-local' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'bound tail' } },
    })
    host.emitStream({ agent: { session: { id: 'main-local' } }, frame: { type: 'end' } })

    await waitFor(
      () =>
        server.receivedWs
          .slice(beforeBound)
          .find((m) => m.type === 'turn_completed' && m.room_id === 'room-9'),
      2_000,
      'bound turn_completed',
    )
    const boundDelta = server.receivedWs
      .slice(beforeBound)
      .find((m) => m.type === 'stream_delta' && m.room_id === 'room-9')
    assert.equal(boundDelta?.delta, 'bound tail')
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('registers flock_mcp_list, flock_mcp_schema, and flock_mcp_call forwarding X-Flock-Peer, Bearer token, and zero-interference schemas', async () => {
  const token = 'mcp-gateway-bearer-token-123'
  const prevAuthEnv = process.env.FLOCK_AUTH_TOKEN
  process.env.FLOCK_AUTH_TOKEN = token

  const server = await startMockFlockServer(token)
  const host = createMockHost()

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    peerId: 'dsh',
    initialBackoffMs: 50,
  })

  try {
    const mcpList = host.registeredTools.get('flock_mcp_list')!.def
    const mcpSchema = host.registeredTools.get('flock_mcp_schema')!.def
    const mcpCall = host.registeredTools.get('flock_mcp_call')!.def

    // Zero-Interference Invariant on tool schemas & descriptions
    for (const tool of [mcpList, mcpSchema, mcpCall]) {
      const schemaText = JSON.stringify({
        description: tool.description,
        parameters: tool.parameters,
      })
      assert.doesNotMatch(schemaText, /api[_-]?key|provider|model|preset/i)
    }

    const listRes = (await mcpList.execute(
      { server: ' context7 ', query: ' docs ' },
      {},
    )) as Record<string, unknown>
    assert.equal(listRes.peer, 'dsh')
    assert.equal((listRes.servers as unknown[]).length, 1)

    const listReq = server.httpRequests.find((r) => r.url === '/api/v1/mcp/tools/list')
    assert.ok(listReq)
    assert.equal(listReq.auth, `Bearer ${token}`)
    assert.equal(listReq.headers['x-flock-peer'], 'dsh')
    assert.equal(listReq.headers['x-flock-tool'], 'flock_mcp_list')
    assert.deepEqual(listReq.body, { server: 'context7', query: 'docs' })

    const emptyListRes = (await mcpList.execute({}, {})) as Record<string, unknown>
    assert.equal(emptyListRes.peer, 'dsh')
    const emptyListReq = server.httpRequests.filter((r) => r.url === '/api/v1/mcp/tools/list')[1]
    assert.deepEqual(emptyListReq.body, {})

    const schemaRes = (await mcpSchema.execute(
      { server: 'context7', tool: 'query-docs' },
      {},
    )) as Record<string, unknown>
    assert.equal(schemaRes.server, 'context7')
    assert.equal(schemaRes.tool, 'query-docs')

    const schemaReq = server.httpRequests.find((r) => r.url === '/api/v1/mcp/tools/schema')
    assert.ok(schemaReq)
    assert.equal(schemaReq.auth, `Bearer ${token}`)
    assert.equal(schemaReq.headers['x-flock-peer'], 'dsh')
    assert.equal(schemaReq.headers['x-flock-tool'], 'flock_mcp_schema')
    assert.deepEqual(schemaReq.body, { server: 'context7', tool: 'query-docs' })

    const callRes = (await mcpCall.execute(
      { server: 'context7', tool: 'query-docs', arguments: { query: 'axum' } },
      {},
    )) as Record<string, unknown>
    assert.equal(callRes.isError, false)
    assert.deepEqual(callRes.echoedArguments, { query: 'axum' })

    const callDefaultRes = (await mcpCall.execute(
      { server: 'context7', tool: 'ping' },
      {},
    )) as Record<string, unknown>
    assert.deepEqual(callDefaultRes.echoedArguments, {})

    const callReqs = server.httpRequests.filter((r) => r.url === '/api/v1/mcp/tools/call')
    assert.equal(callReqs.length, 2)
    assert.equal(callReqs[0].auth, `Bearer ${token}`)
    assert.equal(callReqs[0].headers['x-flock-peer'], 'dsh')
    assert.deepEqual(callReqs[0].body, {
      server: 'context7',
      tool: 'query-docs',
      arguments: { query: 'axum' },
    })
    assert.deepEqual(callReqs[1].body, {
      server: 'context7',
      tool: 'ping',
      arguments: {},
    })

    // Input validation guards
    await assert.rejects(() => mcpSchema.execute({ server: '', tool: 'x' }, {}), /server/)
    await assert.rejects(() => mcpCall.execute({ server: 's', tool: '' }, {}), /tool/)
    await assert.rejects(
      () => mcpCall.execute({ server: 's', tool: 't', arguments: ['bad'] }, {}),
      /arguments must be a JSON object/,
    )
  } finally {
    host.disposeAll()
    await server.close()
    if (prevAuthEnv === undefined) delete process.env.FLOCK_AUTH_TOKEN
    else process.env.FLOCK_AUTH_TOKEN = prevAuthEnv
  }
})

test('normalizes updated_at timestamps from milliseconds to Unix seconds in list_sessions and create_session', async () => {
  assert.equal(normalizeUnixSeconds(1733636570999), 1733636570)
  assert.equal(normalizeUnixSeconds(1700000200), 1700000200)
  assert.ok(normalizeUnixSeconds() < 1e11)

  const server = await startMockFlockServer()
  const host = createMockHost({
    sessions: [
      { sessionId: 'sess-ms', title: 'MS Timestamp', updatedAt: 1733636570987, cwd: '/tmp/a' },
      { sessionId: 'sess-sec', title: 'Sec Timestamp', updatedAt: 1700000123, cwd: '/tmp/b' },
    ],
  })

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
  })

  try {
    const snap = await waitFor(
      () => server.receivedWs.find((m) => m.type === 'sessions_snapshot'),
      3_000,
      'sessions_snapshot with normalized timestamps',
    )
    const snapSessions = snap.sessions as Array<{ session_id: string; updated_at: number }>
    assert.equal(snapSessions.find((s) => s.session_id === 'sess-ms')?.updated_at, 1733636570)
    assert.equal(snapSessions.find((s) => s.session_id === 'sess-sec')?.updated_at, 1700000123)

    const createResp = await server.sendRpc('rpc-ts-create', 'create_session', {
      cwd: '/tmp/ts-proj',
    })
    assert.equal(createResp.ok, true)
    const created = createResp.result as { updated_at: number }
    assert.ok(created.updated_at > 1_700_000_000 && created.updated_at < 1e11)
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('FIFO #pendingFlockTurns queue preserves distinct {roomId, messageId} and handles stale turn reset', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost({
    sessions: [{ sessionId: 'sess-fifo', title: 'FIFO', updatedAt: 1700000100 }],
  })

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
  })

  try {
    await waitFor(
      () => server.receivedWs.some((m) => m.type === 'hello'),
      3_000,
      'hello on fifo test',
    )

    // Enqueue two Flock prompts on the same session back-to-back.
    const r1 = await server.sendRpc('rpc-q1', 'inject_prompt', {
      session_id: 'sess-fifo',
      text: 'First task',
      room_id: 'room-A',
      message_id: 'msg-A',
    })
    assert.equal(r1.ok, true)

    const r2 = await server.sendRpc('rpc-q2', 'inject_prompt', {
      session_id: 'sess-fifo',
      text: 'Second task',
      room_id: 'room-B',
      message_id: 'msg-B',
    })
    assert.equal(r2.ok, true)

    // Turn 1 starts, streams, and ends — must bind to room-A / msg-A.
    const beforeT1 = server.receivedWs.length
    host.emitStream({ agent: { session: { id: 'sess-fifo' } }, frame: { type: 'start' } })
    host.emitStream({
      agent: { session: { id: 'sess-fifo' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'Reply A' } },
    })
    // Intentionally omit `end` frame on Turn 1 to also verify stale active turn discard on Turn 2 `start`!
    await waitFor(
      () =>
        server.receivedWs
          .slice(beforeT1)
          .find((m) => m.type === 'stream_delta' && m.room_id === 'room-A' && m.message_id === 'msg-A'),
      2_000,
      'turn 1 stream_delta for room-A/msg-A',
    )

    // Turn 2 starts while Turn 1 never sent `end` — must discard stale turn and consume room-B / msg-B!
    const beforeT2 = server.receivedWs.length
    host.emitStream({ agent: { session: { id: 'sess-fifo' } }, frame: { type: 'start' } })
    host.emitStream({
      agent: { session: { id: 'sess-fifo' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'Reply B' } },
    })
    host.emitStream({ agent: { session: { id: 'sess-fifo' } }, frame: { type: 'end' } })

    const t2Delta = await waitFor(
      () =>
        server.receivedWs
          .slice(beforeT2)
          .find((m) => m.type === 'stream_delta' && m.delta === 'Reply B'),
      2_000,
      'turn 2 stream_delta',
    )
    assert.equal(t2Delta.room_id, 'room-B')
    assert.equal(t2Delta.message_id, 'msg-B')

    const t2Done = await waitFor(
      () =>
        server.receivedWs
          .slice(beforeT2)
          .find((m) => m.type === 'turn_completed'),
      2_000,
      'turn 2 turn_completed',
    )
    assert.equal(t2Done.room_id, 'room-B')
    assert.equal(t2Done.content, 'Reply B')
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('rolls back queued Flock turn if sessionController.prompt throws so local prompts never leak', async () => {
  const server = await startMockFlockServer()
  let shouldThrow = true
  const host = createMockHost({
    sessions: [{ sessionId: 'sess-rb', title: 'Rollback', updatedAt: 1700000100 }],
    onPrompt: () => {
      if (shouldThrow) {
        throw new Error('DSH session busy/rejected')
      }
    },
  })

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
  })

  try {
    await waitFor(
      () => server.receivedWs.some((m) => m.type === 'hello'),
      3_000,
      'hello on rollback test',
    )

    const failedResp = await server.sendRpc('rpc-fail-prompt', 'inject_prompt', {
      session_id: 'sess-rb',
      text: 'This will fail',
      room_id: 'room-secret',
      message_id: 'msg-secret',
    })
    assert.equal(failedResp.ok, false)
    assert.match(String(failedResp.error), /DSH session busy\/rejected/)

    // Now the user runs a LOCAL DSH prompt on the same session — MUST NOT leak to room-secret!
    shouldThrow = false
    const beforeLocal = server.receivedWs.length
    host.emitStream({ agent: { session: { id: 'sess-rb' } }, frame: { type: 'start' } })
    host.emitStream({
      agent: { session: { id: 'sess-rb' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'Private local response' } },
    })
    host.emitStream({ agent: { session: { id: 'sess-rb' } }, frame: { type: 'end' } })

    await waitFor(
      () =>
        server.receivedWs
          .slice(beforeLocal)
          .find((m) => m.type === 'session_state_changed' && m.session_id === 'sess-rb' && m.run_state === 'idle'),
      2_000,
      'local turn idle',
    )

    const leaked = server.receivedWs
      .slice(beforeLocal)
      .filter((m) => m.type === 'stream_delta' || m.type === 'turn_completed')
    assert.deepEqual(leaked, [])
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('error and abort stream frames reset stuck busy turns cleanly to idle', async () => {
  assert.deepEqual(
    readStreamFrame({ agent: { session: { id: 's1' } }, frame: { type: 'abort', reason: 'user cancelled' } }),
    { sessionId: 's1', failed: true, error: 'user cancelled', frameShape: 'frame:type,reason;type=abort' },
  )
  assert.deepEqual(
    readStreamFrame({
      agent: { session: { id: 's1' } },
      frame: { type: 'chunk', chunk: { type: 'error', error: { message: 'stream crashed' } } },
    }),
    { sessionId: 's1', chunkType: 'error', failed: true, error: 'stream crashed' },
  )

  const server = await startMockFlockServer()
  const host = createMockHost({
    sessions: [{ sessionId: 'sess-err', title: 'Error Test', updatedAt: 1700000100 }],
  })

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
  })

  try {
    await waitFor(
      () => server.receivedWs.some((m) => m.type === 'hello'),
      3_000,
      'hello on error frame test',
    )

    await server.sendRpc('rpc-err-inj', 'inject_prompt', {
      session_id: 'sess-err',
      text: 'Trigger error',
      room_id: 'room-err',
    })

    const beforeErr = server.receivedWs.length
    host.emitStream({ agent: { session: { id: 'sess-err' } }, frame: { type: 'start' } })
    host.emitStream({
      agent: { session: { id: 'sess-err' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'partial...' } },
    })
    host.emitStream({
      agent: { session: { id: 'sess-err' } },
      frame: { type: 'chunk', chunk: { type: 'error', error: 'rate limit' } },
    })

    await waitFor(
      () =>
        server.receivedWs
          .slice(beforeErr)
          .find((m) => m.type === 'session_state_changed' && m.session_id === 'sess-err' && m.run_state === 'idle'),
      2_000,
      'idle reset on stream error frame',
    )
    assert.equal(
      server.receivedWs.slice(beforeErr).some((m) => m.type === 'turn_completed'),
      false,
    )
    const errDelta = server.receivedWs
      .slice(beforeErr)
      .find((m) => m.type === 'stream_delta' && m.kind === 'status' && m.is_error === true)
    assert.ok(errDelta, 'expected status error stream_delta on failed turn')
    assert.equal(errDelta.room_id, 'room-err')
    assert.equal(errDelta.delta, 'rate limit')
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('filters delegationDepth > 0 subagents in listSessions and stream/approval events', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost({
    sessions: [
      { sessionId: 'main-0', title: 'Root Session', updatedAt: 1700000100, delegationDepth: 0 },
      { sessionId: 'delegated-1', title: 'Delegated Worker', updatedAt: 1700000200, delegationDepth: 1 },
      { sessionId: 'delegated-hdr', title: 'Header Delegated', updatedAt: 1700000300 },
    ],
    sessionHeaders: {
      'delegated-hdr': { delegationDepth: 2 },
    },
  })

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
  })

  try {
    const snap = await waitFor(
      () => server.receivedWs.find((m) => m.type === 'sessions_snapshot'),
      3_000,
      'snapshot filtering delegationDepth > 0',
    )
    assert.deepEqual(
      (snap.sessions as Array<{ session_id: string }>).map((s) => s.session_id),
      ['main-0'],
    )

    const beforeSub = server.receivedWs.length
    host.emitStream({ agent: { session: { id: 'delegated-hdr' } }, frame: { type: 'start' } })
    host.emitStream({
      agent: { session: { id: 'delegated-hdr' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'hidden' } },
    })
    host.emitStream({ agent: { session: { id: 'delegated-hdr' } }, frame: { type: 'end' } })
    await host.runWaterfall(
      'approval/request',
      { agent: { session: { id: 'delegated-hdr' } }, toolName: 'bash', requestId: 'd-apr' },
      async () => ({ decision: 'allow' }),
    )
    await new Promise((r) => setTimeout(r, 40))
    assert.equal(
      server.receivedWs.slice(beforeSub).some((m) => m.session_id === 'delegated-hdr'),
      false,
    )
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('create_session calls sessionController.rename and NEVER mutates existing workspace title', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost({
    initialWorkspaces: [{ id: 'ws-existing', path: '/tmp/user-repo', title: 'My Custom Workspace' }],
  })

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
  })

  try {
    await waitFor(
      () => server.receivedWs.some((m) => m.type === 'hello'),
      3_000,
      'hello on rename test',
    )

    const resp = await server.sendRpc('rpc-rename-1', 'create_session', {
      cwd: '/tmp/user-repo',
      title: 'Flock Room Task',
    })
    assert.equal(resp.ok, true)
    // Workspace title MUST remain untouched (Zero-Interference)!
    assert.equal(host.workspaceSetTitleCalls.length, 0)
    assert.equal(host.workspaces.get('/tmp/user-repo')?.title, 'My Custom Workspace')
    // Session itself gets renamed via sessionController.rename.
    assert.deepEqual(host.renameCalls, [
      { sessionId: 'session-created-1', title: 'Flock Room Task' },
    ])
  } finally {
    host.disposeAll()
    await server.close()
  }

  // Also verify create_session succeeds gracefully if sessionController.rename throws!
  const server2 = await startMockFlockServer()
  const host2 = createMockHost({
    renameError: new Error('rename unsupported'),
  })
  apply(host2.ctx, {
    wsUrl: server2.wsUrl,
    httpUrl: server2.httpUrl,
    initialBackoffMs: 50,
  })
  try {
    await waitFor(() => server2.receivedWs.some((m) => m.type === 'hello'), 3_000, 'hello 2')
    const resp2 = await server2.sendRpc('rpc-rename-err', 'create_session', {
      cwd: '/tmp/other-repo',
      title: 'Resilient Title',
    })
    assert.equal(resp2.ok, true)
    assert.equal(host2.workspaceSetTitleCalls.length, 0)
  } finally {
    host2.disposeAll()
    await server2.close()
  }
})

test('requestJson enforces timeout and surfaces clear error on malformed JSON', async () => {
  // 1) Malformed JSON response
  const badJsonFetch: typeof fetch = async () =>
    new Response('<html>502 Bad Gateway</html>', { status: 200 })
  const toolsBad = createFlockToolDefinitions({
    httpUrl: 'http://127.0.0.1:47200',
    fetchImpl: badJsonFetch,
  })
  const rosterBad = toolsBad.find((t) => t.name === 'flock_roster')!
  await assert.rejects(() => rosterBad.execute({}, {}), /returned malformed JSON/)

  // 2) Timeout enforcement
  const hangingFetch: typeof fetch = async (_url, init) =>
    await new Promise<Response>((_resolve, reject) => {
      init?.signal?.addEventListener('abort', () => {
        reject(init.signal?.reason ?? new Error('aborted'))
      })
    })
  const toolsTimeout = createFlockToolDefinitions({
    httpUrl: 'http://127.0.0.1:47200',
    requestTimeoutMs: 60,
    fetchImpl: hangingFetch,
  })
  const rosterTimeout = toolsTimeout.find((t) => t.name === 'flock_roster')!
  await assert.rejects(() => rosterTimeout.execute({}, {}), /timed out after 60ms/)
})

test('resolves FLOCK_ADDR fallback and custom peerId WS path with proper precedence', () => {
  const prevWs = process.env.FLOCK_WS_URL
  const prevHttp = process.env.FLOCK_HTTP_URL
  const prevAddr = process.env.FLOCK_ADDR

  try {
    delete process.env.FLOCK_WS_URL
    delete process.env.FLOCK_HTTP_URL
    delete process.env.FLOCK_ADDR

    assert.equal(resolveFlockWsUrl(), 'ws://127.0.0.1:47200/ws/adapter/dsh')
    assert.equal(resolveFlockWsUrl(undefined, 'dsh-work'), 'ws://127.0.0.1:47200/ws/adapter/dsh-work')
    assert.equal(
      resolveFlockWsUrl(undefined, 'dsh/team 1'),
      'ws://127.0.0.1:47200/ws/adapter/dsh%2Fteam%201',
    )
    assert.equal(resolveFlockHttpUrl(), 'http://127.0.0.1:47200')

    process.env.FLOCK_ADDR = '127.0.0.1:48123'
    assert.equal(resolveFlockWsUrl(undefined, 'dsh-custom'), 'ws://127.0.0.1:48123/ws/adapter/dsh-custom')
    assert.equal(resolveFlockHttpUrl(), 'http://127.0.0.1:48123')

    process.env.FLOCK_ADDR = 'https://flock.local:48443/'
    assert.equal(resolveFlockWsUrl(undefined, 'dsh'), 'wss://flock.local:48443/ws/adapter/dsh')
    assert.equal(resolveFlockHttpUrl(), 'https://flock.local:48443')

    // Explicit FLOCK_WS_URL / FLOCK_HTTP_URL override FLOCK_ADDR.
    process.env.FLOCK_WS_URL = 'ws://127.0.0.1:49000/ws/adapter/override'
    process.env.FLOCK_HTTP_URL = 'http://127.0.0.1:49000/'
    assert.equal(resolveFlockWsUrl(undefined, 'dsh-custom'), 'ws://127.0.0.1:49000/ws/adapter/override')
    assert.equal(resolveFlockHttpUrl(), 'http://127.0.0.1:49000')

    // Direct function override wins over everything.
    assert.equal(
      resolveFlockWsUrl('ws://127.0.0.1:50000/ws/adapter/direct', 'dsh-custom'),
      'ws://127.0.0.1:50000/ws/adapter/direct',
    )

    // FlockWsClient uses peerId in default URL when wsUrl is omitted.
    delete process.env.FLOCK_WS_URL
    process.env.FLOCK_ADDR = '127.0.0.1:47555'
    const client = new FlockWsClient({ peerId: 'dsh-beta' })
    assert.equal(client.url, 'ws://127.0.0.1:47555/ws/adapter/dsh-beta')
  } finally {
    if (prevWs === undefined) delete process.env.FLOCK_WS_URL
    else process.env.FLOCK_WS_URL = prevWs
    if (prevHttp === undefined) delete process.env.FLOCK_HTTP_URL
    else process.env.FLOCK_HTTP_URL = prevHttp
    if (prevAddr === undefined) delete process.env.FLOCK_ADDR
    else process.env.FLOCK_ADDR = prevAddr
  }
})

test('flock_sessiongraph tool description and source schema list all 10 sources', () => {
  const tools = createFlockToolDefinitions({ httpUrl: 'http://127.0.0.1:47200' })
  const sgTool = tools.find((t) => t.name === 'flock_sessiongraph')!
  assert.ok(sgTool)

  const expectedSources = [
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
  ]
  const sourceProp = sgTool.parameters.properties.source as {
    description: string
    enum?: string[]
  }
  assert.deepEqual(sourceProp.enum, expectedSources)
  for (const source of expectedSources) {
    assert.match(sgTool.description, new RegExp(`\\b${source}\\b`))
    assert.match(sourceProp.description, new RegExp(`\\b${source}\\b`))
  }
  assert.doesNotMatch(
    JSON.stringify({ description: sgTool.description, parameters: sgTool.parameters }),
    /api[_-]?key|provider|model|preset/i,
  )
})

test('live DSH lifecycle events trigger debounced sessions_snapshot and clear errored turns', async () => {
  const server = await startMockFlockServer()
  const mutableSessions: SessionSummary[] = [
    { sessionId: 'sess-1', title: 'Initial', updatedAt: 1700000100 },
  ]
  const host = createMockHost({ sessions: mutableSessions })

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
    snapshotDebounceMs: 40,
  })

  try {
    await waitFor(
      () => server.receivedWs.some((m) => m.type === 'sessions_snapshot'),
      3_000,
      'initial sessions_snapshot',
    )

    // Burst of api-session/added + session/created should coalesce into a single debounced snapshot!
    const snapCountBefore = server.receivedWs.filter((m) => m.type === 'sessions_snapshot').length
    mutableSessions.push({ sessionId: 'sess-2', title: 'Newly Created', updatedAt: 1733636570500 })
    host.emitEvent('session/created', { id: 'sess-2', header: { title: 'Newly Created' } })
    host.emitEvent('api-session/added', { sessionId: 'sess-2', title: 'Newly Created', updatedAt: 1733636570500 })

    const updatedSnap = await waitFor(
      () => {
        const snaps = server.receivedWs.filter((m) => m.type === 'sessions_snapshot')
        return snaps.length > snapCountBefore ? snaps[snaps.length - 1] : undefined
      },
      2_000,
      'debounced sessions_snapshot after api-session/added',
    )
    const snapIds = (updatedSnap.sessions as Array<{ session_id: string }>).map((s) => s.session_id)
    assert.deepEqual(snapIds, ['sess-1', 'sess-2'])
    // Wait briefly to confirm burst was coalesced to 1 extra snapshot, not 2.
    await new Promise((r) => setTimeout(r, 70))
    assert.equal(
      server.receivedWs.filter((m) => m.type === 'sessions_snapshot').length,
      snapCountBefore + 1,
    )

    // api-session/removed triggers another snapshot reflecting removal.
    const snapBeforeRemove = server.receivedWs.filter((m) => m.type === 'sessions_snapshot').length
    mutableSessions.splice(1, 1)
    host.emitEvent('api-session/removed', 'sess-2')
    const afterRemoveSnap = await waitFor(
      () => {
        const snaps = server.receivedWs.filter((m) => m.type === 'sessions_snapshot')
        return snaps.length > snapBeforeRemove ? snaps[snaps.length - 1] : undefined
      },
      2_000,
      'debounced sessions_snapshot after api-session/removed',
    )
    assert.deepEqual(
      (afterRemoveSnap.sessions as Array<{ session_id: string }>).map((s) => s.session_id),
      ['sess-1'],
    )

    // api-session/error clears active turn and emits session_state_changed(idle).
    host.emitStream({ agent: { session: { id: 'sess-1' } }, frame: { type: 'start' } })
    await waitFor(
      () =>
        server.receivedWs.find(
          (m) => m.type === 'session_state_changed' && m.session_id === 'sess-1' && m.run_state === 'busy',
        ),
      2_000,
      'sess-1 busy',
    )
    const beforeApiError = server.receivedWs.length
    host.emitEvent('api-session/error', 'sess-1', new Error('backend crashed'))
    await waitFor(
      () =>
        server.receivedWs
          .slice(beforeApiError)
          .find((m) => m.type === 'session_state_changed' && m.session_id === 'sess-1' && m.run_state === 'idle'),
      2_000,
      'sess-1 idle after api-session/error',
    )
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('WS keepalive sends periodic pings and reconnects when pong times out', async () => {
  const received: Array<Record<string, unknown>> = []
  let connectionCount = 0
  let respondToPing = false

  const httpServer = createServer((_req, res) => {
    res.statusCode = 404
    res.end()
  })
  await new Promise<void>((r) => httpServer.listen(0, '127.0.0.1', () => r()))
  const addr = httpServer.address()
  assert.ok(addr && typeof addr !== 'string')

  const wss = new WebSocketServer({ server: httpServer, path: '/ws/adapter/dsh' })
  wss.on('connection', (ws) => {
    connectionCount += 1
    ws.on('message', (data) => {
      const msg = JSON.parse(data.toString()) as Record<string, unknown>
      received.push(msg)
      if (msg.type === 'ping' && respondToPing) {
        ws.send(JSON.stringify({ type: 'pong', ts: msg.ts }))
      }
    })
  })

  const client = new FlockWsClient({
    url: `ws://127.0.0.1:${addr.port}/ws/adapter/dsh`,
    initialBackoffMs: 50,
    maxBackoffMs: 100,
    pingIntervalMs: 50,
    pongTimeoutMs: 50,
  })
  client.start()

  try {
    // 1) Server ignores pings -> client sends ping, hits pong timeout, terminates & reconnects.
    await waitFor(
      () => received.some((m) => m.type === 'ping') && connectionCount >= 2,
      3_000,
      'keepalive ping timeout reconnect',
    )

    // 2) Now server responds with pong -> connection stays stable without dropping.
    respondToPing = true
    const countAfterEnable = connectionCount
    const pingsBefore = received.filter((m) => m.type === 'ping').length
    await waitFor(
      () => received.filter((m) => m.type === 'ping').length >= pingsBefore + 2,
      2_000,
      'multiple answered pings',
    )
    assert.equal(connectionCount, countAfterEnable)
  } finally {
    client.stop()
    for (const ws of wss.clients) ws.terminate()
    await new Promise<void>((r) => wss.close(() => r()))
    await new Promise<void>((r) => httpServer.close(() => r()))
  }
})

test('sentViaFlockSend suppresses closing chatter on turn_completed, listSessions stays busy after inject_prompt, and wsClient restarts after stop()', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost({
    sessions: [
      { sessionId: 'sess-p0', title: 'P0 Guard', updatedAt: 1700000100, runState: 'idle' },
      { sessionId: 'sess-local-send', title: 'Local Send', updatedAt: 1700000200, runState: 'idle' },
    ],
  })

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
  })

  try {
    await waitFor(
      () => server.receivedWs.some((m) => m.type === 'hello'),
      3_000,
      'hello on p0 guard test',
    )

    // 1. After inject_prompt succeeds (and BEFORE DSH emits any `start` frame),
    //    list_sessions MUST report `run_state: 'busy'` so Hub never clobbers optimistic Busy.
    const injResp = await server.sendRpc('rpc-p0-inj', 'inject_prompt', {
      session_id: 'sess-p0',
      text: 'Do work',
      room_id: 'room-p0',
      message_id: 'msg-p0',
    })
    assert.equal(injResp.ok, true)

    const listResp = await server.sendRpc('rpc-p0-list', 'list_sessions', {})
    assert.equal(listResp.ok, true)
    const listed = listResp.result as Array<{ session_id: string; run_state: string }>
    assert.equal(
      listed.find((s) => s.session_id === 'sess-p0')?.run_state,
      'busy',
      'list_sessions must report busy immediately after inject_prompt before start frame',
    )
    assert.equal(listed.find((s) => s.session_id === 'sess-local-send')?.run_state, 'idle')

    // 2. When a turn calls `flock_send` (setting sentViaFlockSend), `turn_completed` MUST emit empty content
    //    so closing chatter to the human never duplicates into the room.
    host.emitStream({ agent: { session: { id: 'sess-local-send' } }, frame: { type: 'start' } })
    const sendTool = host.registeredTools.get('flock_send')!.def
    await sendTool.execute(
      {
        room_id: 'room-9',
        targets: [{ peer_id: 'antigravity', session_strategy: { kind: 'auto' } }],
        content: 'Actual message for Antigravity',
      },
      { agent: { session: { id: 'sess-local-send' } } },
    )

    const beforeEnd = server.receivedWs.length
    host.emitStream({
      agent: { session: { id: 'sess-local-send' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'Sent to Antigravity!' } },
    })
    host.emitStream({ agent: { session: { id: 'sess-local-send' } }, frame: { type: 'end' } })

    const completed = await waitFor(
      () =>
        server.receivedWs
          .slice(beforeEnd)
          .find((m) => m.type === 'turn_completed' && m.session_id === 'sess-local-send'),
      2_000,
      'turn_completed after flock_send',
    )
    assert.equal(completed.room_id, 'room-9')
    assert.equal(
      completed.content,
      '',
      'turn_completed must send empty content when turn already called flock_send',
    )

    // 3. FlockWsClient.start() after stop() actually reconnects!
    const runtime = host.provided.get('flockBridge') as {
      start: () => void
      stop: () => void
      wsClient: FlockWsClient
    }
    assert.ok(runtime)
    const hellosBefore = server.receivedWs.filter((m) => m.type === 'hello').length
    runtime.stop()
    assert.equal(runtime.wsClient.connected, false)
    runtime.start()
    await waitFor(
      () => server.receivedWs.filter((m) => m.type === 'hello').length > hellosBefore,
      3_000,
      'reconnect hello after runtime.stop() -> runtime.start()',
    )
    assert.equal(runtime.wsClient.connected, true)
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('FlockWsClient queues lifecycle frames while disconnected and api-session/error notifies bound room', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost({
    sessions: [
      { sessionId: 'sess-err-evt', title: 'Error Event', updatedAt: 1700000100, runState: 'idle' },
    ],
  })

  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    initialBackoffMs: 50,
  })

  try {
    await waitFor(
      () => server.receivedWs.some((m) => m.type === 'hello'),
      3_000,
      'hello on disconnect queue test',
    )

    // 1. api-session/error on a bound Flock turn emits status error delta + idle without turn_completed
    await server.sendRpc('rpc-err-evt', 'inject_prompt', {
      session_id: 'sess-err-evt',
      text: 'Do failing work',
      room_id: 'room-err-evt',
      message_id: 'msg-err-evt',
    })
    const beforeEvt = server.receivedWs.length
    host.emitStream({ agent: { session: { id: 'sess-err-evt' } }, frame: { type: 'start' } })
    host.emitEvent('api-session/error', 'sess-err-evt', new Error('upstream boom'))

    await waitFor(
      () =>
        server.receivedWs
          .slice(beforeEvt)
          .find((m) => m.type === 'session_state_changed' && m.session_id === 'sess-err-evt' && m.run_state === 'idle'),
      2_000,
      'idle after api-session/error',
    )
    const errStatus = server.receivedWs
      .slice(beforeEvt)
      .find((m) => m.type === 'stream_delta' && m.kind === 'status' && m.is_error === true)
    assert.ok(errStatus, 'api-session/error must emit error status delta to room')
    assert.equal(errStatus.room_id, 'room-err-evt')
    assert.match(String(errStatus.delta), /upstream boom/)
    assert.equal(
      server.receivedWs.slice(beforeEvt).some((m) => m.type === 'turn_completed'),
      false,
    )

    // 2. While disconnected (before socket opens), critical lifecycle messages queue up & flush after hello
    const wsClient = new FlockWsClient({
      url: server.wsUrl,
      peerId: 'dsh-queued',
      initialBackoffMs: 50,
    })
    const beforeQueue = server.receivedWs.length
    assert.equal(
      wsClient.send({
        type: 'stream_delta',
        peer_id: 'dsh-queued',
        session_id: 's-q',
        room_id: 'r-q',
        kind: 'text',
        delta: 'volatile-chunk',
      }),
      false,
    )
    wsClient.send({
      type: 'session_state_changed',
      peer_id: 'dsh-queued',
      session_id: 's-q',
      run_state: 'busy',
    })
    wsClient.send({
      type: 'session_state_changed',
      peer_id: 'dsh-queued',
      session_id: 's-q',
      run_state: 'idle',
    })
    wsClient.send({
      type: 'turn_completed',
      peer_id: 'dsh-queued',
      session_id: 's-q',
      room_id: 'r-q',
      content: 'buffered final reply',
    })
    // 1 coalesced session_state_changed + 1 turn_completed (volatile stream_delta dropped)
    assert.equal(wsClient.pendingOutboundCount, 2)

    wsClient.start()
    await waitFor(
      () =>
        server.receivedWs
          .slice(beforeQueue)
          .some((m) => m.type === 'turn_completed' && m.peer_id === 'dsh-queued'),
      3_000,
      'queued turn_completed flushed on connect',
    )
    const flushed = server.receivedWs.slice(beforeQueue).filter((m) => m.peer_id === 'dsh-queued')
    assert.equal(flushed[0]?.type, 'hello')
    assert.equal(flushed.some((m) => m.type === 'stream_delta'), false)
    const stateMsgs = flushed.filter((m) => m.type === 'session_state_changed')
    assert.equal(stateMsgs.length, 1)
    assert.equal(stateMsgs[0]?.run_state, 'idle')
    const tc = flushed.find((m) => m.type === 'turn_completed')
    assert.equal(tc?.content, 'buffered final reply')
    assert.equal(wsClient.pendingOutboundCount, 0)
    wsClient.stop()
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('flock_wait_inbox tool long-polls room wait endpoint with after_message_id and timeout', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost()
  apply(host.ctx, { wsUrl: server.wsUrl, httpUrl: server.httpUrl })
  try {
    const waitTool = host.registeredTools.get('flock_wait_inbox')?.def
    assert.ok(waitTool, 'flock_wait_inbox must be registered on DSH tools')
    const out = (await waitTool.execute(
      {
        room_id: 'room-9',
        after_message_id: 'm1',
        timeout_secs: 15,
      },
      { agent: { session: { id: 'dsh-sess-1' } } },
    )) as Record<string, unknown>
    assert.equal(out.room_id, 'room-9')
    assert.equal(out.timed_out, false)
    assert.equal(Array.isArray(out.messages), true)
    assert.equal(
      server.httpRequests.some(
        (r) =>
          r.method === 'GET' &&
          r.url.includes('/api/v1/rooms/room-9/wait?') &&
          r.url.includes('after_message_id=m1') &&
          r.url.includes('exclude_peer=dsh') &&
          r.url.includes('timeout_secs=15'),
      ),
      true,
    )

    const goalOut = (await waitTool.execute(
      {
        goal_id: 'goal-1',
        after_message_id: 'mg-1',
        timeout_secs: 20,
      },
      { agent: { session: { id: 'dsh-sess-1' } } },
    )) as Record<string, unknown>
    assert.equal(goalOut.goal_id, 'goal-1')
    assert.equal(goalOut.timed_out, false)
    assert.equal(
      server.httpRequests.some(
        (r) =>
          r.method === 'GET' &&
          r.url.includes('/api/v1/goals/goal-1/wait?') &&
          r.url.includes('after_message_id=mg-1') &&
          r.url.includes('exclude_peer=dsh') &&
          r.url.includes('timeout_secs=20'),
      ),
      true,
    )

    await assert.rejects(
      async () => {
        await waitTool.execute({}, { agent: { session: { id: 'dsh-sess-1' } } })
      },
      /requires either room_id or goal_id/i,
    )
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('flock_goal tool forwards create, get, report, and control with DSH peer/session context', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost()
  apply(host.ctx, { wsUrl: server.wsUrl, httpUrl: server.httpUrl })
  try {
    const goalTool = host.registeredTools.get('flock_goal')?.def
    assert.ok(goalTool, 'flock_goal must be registered on DSH tools')

    const created = (await goalTool.execute(
      {
        operation: 'create',
        title: 'Ship Goal DAG',
        description: 'End-to-end test',
        workspace_path: '/Users/admin/www/flock',
        tasks: [
          {
            key: 't1',
            title: 'Task 1',
            instruction: 'Do 1',
            assignee_peer: 'claude',
          },
        ],
      },
      { agent: { session: { id: 'dsh-origin-7' } } },
    )) as Record<string, unknown>
    assert.equal((created.goal as Record<string, unknown>).id, 'goal-1')
    const postCreate = server.httpRequests.find((r) => r.method === 'POST' && r.url === '/api/v1/goals')
    assert.ok(postCreate)
    assert.equal((postCreate.body as Record<string, unknown>).from_peer, 'dsh')
    assert.equal((postCreate.body as Record<string, unknown>).from_session, 'dsh-origin-7')

    const fetched = (await goalTool.execute(
      { operation: 'get', goal_id: 'goal-1' },
      {},
    )) as Record<string, unknown>
    assert.equal((fetched.goal as Record<string, unknown>).id, 'goal-1')

    const reported = (await goalTool.execute(
      { operation: 'report', task_id: 'gtask-1', status: 'done', summary: 'All done' },
      { agent: { session: { id: 'dsh-worker-9' } } },
    )) as Record<string, unknown>
    assert.equal((reported.goal as Record<string, unknown>).status, 'completed')

    const controlled = (await goalTool.execute(
      { operation: 'control', goal_id: 'goal-1', action: 'pause' },
      {},
    )) as Record<string, unknown>
    assert.equal((controlled.goal as Record<string, unknown>).status, 'paused')
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('multi-step tool loop defers turn_completed and keeps room binding until api-session/status idle', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost()
  apply(host.ctx, { wsUrl: server.wsUrl, httpUrl: server.httpUrl })
  try {
    await waitFor(() => server.receivedWs.some((m) => m.type === 'hello'), 3_000, 'ws hello')
    const rpc = await server.sendRpc('rpc-goal-dsh-1', 'inject_prompt', {
      session_id: 'sess-goal-dsh',
      room_id: 'room-goal-1',
      message_id: 'msg-goal-1',
      text: 'Execute Goal task',
    })
    assert.equal(rpc.ok, true)

    const before = server.receivedWs.length

    // DSH marks session running and streams step 1 (text + tool_call + end)
    host.emitEvent('api-session/status', 'sess-goal-dsh', true)
    host.emitStream({ agent: { session: { id: 'sess-goal-dsh' } }, frame: { type: 'start' } })
    host.emitStream({
      agent: { session: { id: 'sess-goal-dsh' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'Reading upstream files...' } },
    })
    host.emitStream({
      agent: { session: { id: 'sess-goal-dsh' } },
      frame: {
        type: 'chunk',
        chunk: { type: 'tool-call', toolCallId: 'tc-1', toolName: 'read_file', input: '{}' },
      },
    })
    host.emitStream({ agent: { session: { id: 'sess-goal-dsh' } }, frame: { type: 'end' } })

    await new Promise((r) => setTimeout(r, 80))
    const mid = server.receivedWs.slice(before)
    assert.equal(
      mid.some((m) => m.type === 'turn_completed'),
      false,
      'intermediate step end during api-session/status=true MUST NOT emit turn_completed',
    )
    assert.equal(
      mid.some((m) => m.type === 'session_state_changed' && m.run_state === 'idle'),
      false,
      'intermediate step end MUST NOT mark session idle',
    )

    // Step 2: tool finishes, model emits final text, end frame, then api-session/status=false
    host.emitStream({ agent: { session: { id: 'sess-goal-dsh' } }, frame: { type: 'start' } })
    host.emitStream({
      agent: { session: { id: 'sess-goal-dsh' } },
      frame: {
        type: 'chunk',
        chunk: { type: 'tool-result', toolCallId: 'tc-1', toolName: 'read_file', output: 'ok' },
      },
    })
    host.emitStream({
      agent: { session: { id: 'sess-goal-dsh' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: ' Done!' } },
    })
    host.emitStream({ agent: { session: { id: 'sess-goal-dsh' } }, frame: { type: 'end' } })
    host.emitEvent('api-session/status', 'sess-goal-dsh', false)

    const tc = await waitFor(
      () =>
        server.receivedWs
          .slice(before)
          .find((m) => m.type === 'turn_completed' && m.session_id === 'sess-goal-dsh'),
      3_000,
      'turn_completed after api-session/status=false',
    )
    assert.equal(tc.room_id, 'room-goal-1')
    assert.equal(tc.content, 'Reading upstream files... Done!')
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('list_sessions stays busy during api-session/status running and transient false blip with tool step', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost({
    sessions: [
      {
        sessionId: 'sess-dsh-busy',
        title: '[Goal] Deep audit',
        cwd: '/tmp/ws',
        runState: 'idle',
        updatedAt: Math.floor(Date.now() / 1000),
      },
    ],
  })
  apply(host.ctx, {
    wsUrl: server.wsUrl,
    httpUrl: server.httpUrl,
    toolStepEndFallbackMs: 250,
  })
  try {
    await waitFor(() => server.receivedWs.some((m) => m.type === 'hello'), 3_000, 'ws hello')
    await server.sendRpc('rpc-inject-busy', 'inject_prompt', {
      session_id: 'sess-dsh-busy',
      room_id: 'room-goal-2',
      message_id: 'msg-goal-2',
      text: 'Run audit',
    })

    // Step 1: visible progress text + tool call + transient api-session/status=false blip
    host.emitEvent('api-session/status', { sessionId: 'sess-dsh-busy', isRunning: true })
    host.emitStream({ agent: { session: { id: 'sess-dsh-busy' } }, frame: { type: 'start' } })
    host.emitStream({
      agent: { session: { id: 'sess-dsh-busy' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'Working on step 1...' } },
    })
    host.emitStream({
      agent: { session: { id: 'sess-dsh-busy' } },
      frame: {
        type: 'chunk',
        chunk: { type: 'tool-call', toolCallId: 'tc-blip', toolName: 'read', input: '{}' },
      },
    })
    host.emitStream({ agent: { session: { id: 'sess-dsh-busy' } }, frame: { type: 'end' } })
    // Transient false while tool is still in flight
    host.emitEvent('api-session/status', 'sess-dsh-busy', false)

    const listedMid = await server.sendRpc('rpc-list-mid', 'list_sessions', {})
    const sessionsMid = listedMid.result as Array<Record<string, unknown>>
    const targetMid = sessionsMid.find((s) => s.session_id === 'sess-dsh-busy')
    assert.equal(targetMid?.run_state, 'busy', 'list_sessions must stay busy while tool is in flight')

    // Tool result arrives, next step starts before deferred timer fires
    host.emitStream({
      agent: { session: { id: 'sess-dsh-busy' } },
      frame: {
        type: 'chunk',
        chunk: { type: 'tool-result', toolCallId: 'tc-blip', toolName: 'read', output: 'data' },
      },
    })
    host.emitEvent('api-session/status', 'sess-dsh-busy', true)
    host.emitStream({ agent: { session: { id: 'sess-dsh-busy' } }, frame: { type: 'start' } })
    host.emitStream({
      agent: { session: { id: 'sess-dsh-busy' } },
      frame: { type: 'chunk', chunk: { type: 'text-delta', text: ' All finished.' } },
    })
    host.emitStream({ agent: { session: { id: 'sess-dsh-busy' } }, frame: { type: 'end' } })
    host.emitEvent('api-session/status', 'sess-dsh-busy', false)

    const tc = await waitFor(
      () =>
        server.receivedWs.find(
          (m) => m.type === 'turn_completed' && m.session_id === 'sess-dsh-busy',
        ),
      3_000,
      'turn_completed after real end',
    )
    assert.equal(tc.content, 'Working on step 1... All finished.')
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('flock_sessiongraph forwards node filter and flock_goal forwards task workspace_path', async () => {
  const captured: Array<{ url: string; body: Record<string, unknown> }> = []
  const fakeFetch: typeof fetch = async (input, init) => {
    const url = typeof input === 'string' ? input : input.toString()
    const body =
      typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : {}
    captured.push({ url, body })
    return new Response(JSON.stringify({ ok: true }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  }
  const defs = createFlockToolDefinitions({
    httpUrl: 'http://127.0.0.1:47200',
    peerId: 'dsh',
    authToken: 'test-token',
    fetchImpl: fakeFetch,
  })
  const sg = defs.find((d) => d.name === 'flock_sessiongraph')!
  const goal = defs.find((d) => d.name === 'flock_goal')!
  assert.ok('node' in (sg.parameters as { properties: Record<string, unknown> }).properties)

  await sg.execute(
    { operation: 'search', query: 'federation', node: 'all' },
    { agent: {} } as never,
  )
  await goal.execute(
    {
      operation: 'create',
      title: 'Cross machine test',
      description: 'Run on win',
      workspace_path: '/Users/demo/repo',
      tasks: [
        {
          key: 't1',
          title: 'Win task',
          instruction: 'Inspect repo',
          assignee_peer: 'win:claude',
          workspace_path: 'C:\\repo',
        },
      ],
    },
    { agent: {} } as never,
  )

  assert.equal(captured[0].url, 'http://127.0.0.1:47200/api/v1/sessiongraph/query')
  assert.equal(captured[0].body.node, 'all')
  assert.equal(captured[1].url, 'http://127.0.0.1:47200/api/v1/goals')
  assert.equal(
    ((captured[1].body.tasks as Array<Record<string, unknown>>)[0] ?? {}).workspace_path,
    'C:\\repo',
  )
})

test('flock_memory uses scoped local search and forwards adaptive startup', async () => {
  const calls: URL[] = []
  const memory = createFlockToolDefinitions({
    httpUrl: 'http://127.0.0.1:47200', peerId: 'dsh',
    fetchImpl: async (input) => {
      calls.push(new URL(String(input)))
      return new Response('{"notes":[]}', { headers: { 'content-type': 'application/json' } })
    },
  }).find((tool) => tool.name === 'flock_memory')!
  const args = { query: '数据库', workspace: '/one/api', agent: 'dsh', limit: 3 }
  for (const mode of ['vault', 'combined']) {
    await memory.execute({ ...args, action: 'index', mode }, { agent: {} })
    const url = calls.at(-1)!
    assert.equal(url.pathname, '/api/v1/sessiongraph/vault-search')
    assert.equal(url.searchParams.get('history') === 'true', mode === 'combined')
    assert.equal(url.searchParams.get('workspace'), args.workspace)
    assert.equal(url.searchParams.get('query'), args.query)
  }
  await memory.execute({ ...args, action: 'context', adaptive: true }, { agent: {} })
  assert.equal(calls.at(-1)!.searchParams.get('adaptive'), 'true')
  await assert.rejects(memory.execute({ ...args, action: 'index', mode: 'vault', node: 'all' }, { agent: {} }), /local/)
  assert.equal(calls.length, 3)
})

test('flock_memory index forwards the SessionGraph query route', async () => {
  let request: { url: string; method: string; body: Record<string, unknown>; headers: Headers } | undefined
  const memory = createFlockToolDefinitions({
    httpUrl: 'http://127.0.0.1:47200',
    peerId: 'dsh',
    fetchImpl: async (input, init) => {
      request = {
        url: String(input),
        method: init?.method ?? 'GET',
        body: JSON.parse(String(init?.body)) as Record<string, unknown>,
        headers: new Headers(init?.headers),
      }
      return new Response('{"ok":true}', {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    },
  }).find((tool) => tool.name === 'flock_memory')!

  await memory.execute(
    {
      action: 'index',
      mode: 'cards',
      sessionId: 'session-1',
      around_seq: 7,
      max_chars: 800,
    },
    { agent: {} },
  )

  assert.equal(request?.url, 'http://127.0.0.1:47200/api/v1/sessiongraph/query')
  assert.equal(request?.method, 'POST')
  assert.deepEqual(request?.body, {
    operation: 'recall',
    session_id: 'session-1',
    around_seq: 7,
    max_chars: 800,
  })
  assert.equal(request?.headers.get('x-flock-tool'), 'flock_memory')
  assert.equal(request?.headers.get('x-flock-peer'), 'dsh')
})

test('flock_memory forwards all SessionGraph, Vault, maintenance, and alias routes', async () => {
  const calls: Array<{
    method: string
    url: string
    body: unknown
    headers: Headers
  }> = []
  const defs = createFlockToolDefinitions({
    httpUrl: 'http://127.0.0.1:47200',
    peerId: 'dsh',
    fetchImpl: async (input, init) => {
      calls.push({
        method: init?.method ?? 'GET',
        url: String(input),
        body: typeof init?.body === 'string' && init.body ? JSON.parse(init.body) : null,
        headers: new Headers(init?.headers),
      })
      return new Response('{"ok":true}', {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    },
  })
  const memory = defs.find((tool) => tool.name === 'flock_memory')!

  await memory.execute({ action: 'timeline', sessionId: 's-1', since: 10 }, { agent: {} })
  await memory.execute({ action: 'details', session_id: 's-1', seq: 8 }, { agent: {} })
  await memory.execute({ action: 'evidence', session_id: 's-1', seq: 9, windowAfter: 2 }, { agent: {} })
  await memory.execute(
    { action: 'context', workspace: '/repo', agent: 'dsh', query: 'vault', limit: 5, maxTokens: 200 },
    { agent: {} },
  )
  await memory.execute(
    {
      action: 'vault_list',
      scope: 'workspace',
      workspace: '/repo',
      type: 'project',
      staleOnly: true,
      stalenessDays: 14,
      limit: 10,
    },
    { agent: {} },
  )
  await memory.execute(
    {
      action: 'vault_save',
      id: 'note-1',
      scope: 'workspace',
      workspace: '/repo',
      type: 'project',
      title: 'Release note',
      body: 'content',
      tags: ['release'],
      draft: false,
      ifMatch: 'etag-1',
    },
    { agent: {} },
  )
  await memory.execute(
    { action: 'vault_delete', id: 'note/one', scope: 'workspace', workspace: '/repo', if_match: 'etag-2' },
    { agent: {} },
  )
  await memory.execute(
    {
      action: 'vault_consolidate',
      scope: 'global',
      dryRun: true,
      pruneStale: true,
      ifMatch: 'etag-3',
    },
    { agent: {} },
  )
  await memory.execute(
    { action: 'vault_maintain', maintenanceAction: 'vacuum', days: 30, maxMb: 64, dry_run: false },
    { agent: {} },
  )
  await memory.execute({ action: 'vault_read', id: 'note-1' }, { agent: {} })
  await memory.execute({ action: 'vault_get', scope: 'global' }, { agent: {} })
  await memory.execute(
    { action: 'vault_write', type: 'reference', content: 'new note' },
    { agent: {} },
  )
  await memory.execute(
    { action: 'vault_edit', id: 'note-1', type: 'reference', content: 'edited' },
    { agent: {} },
  )
  await memory.execute(
    { action: 'vault_move', id: 'note-1', scope: 'agent', agent: 'dsh', type: 'reference', content: 'moved' },
    { agent: {} },
  )

  assert.equal(calls[0].url, 'http://127.0.0.1:47200/api/v1/sessiongraph/query')
  assert.deepEqual(calls[0].body, { operation: 'timeline', session_id: 's-1', since: 10 })
  assert.deepEqual(calls[1].body, {
    operation: 'session',
    session_id: 's-1',
    seq: 8,
    around_seq: 8,
    fold_tools: true,
    max_chars: 10_000,
  })
  assert.deepEqual(calls[2].body, {
    operation: 'event',
    session_id: 's-1',
    seq: 9,
    window_after: 2,
  })
  const contextUrl = new URL(calls[3].url)
  assert.equal(contextUrl.pathname, '/api/v1/sessiongraph/context')
  assert.equal(contextUrl.searchParams.get('max_tokens'), '200')
  assert.equal(contextUrl.searchParams.get('workspace'), '/repo')
  const listUrl = new URL(calls[4].url)
  assert.equal(listUrl.pathname, '/api/v1/sessiongraph/vault')
  assert.equal(listUrl.searchParams.get('type'), 'project')
  assert.equal(listUrl.searchParams.get('stale_only'), 'true')
  assert.equal(listUrl.searchParams.get('staleness_days'), '14')
  assert.equal(calls[5].method, 'POST')
  assert.equal(calls[5].url, 'http://127.0.0.1:47200/api/v1/sessiongraph/vault')
  assert.deepEqual(calls[5].body, {
    id: 'note-1',
    scope: 'workspace',
    type: 'project',
    content: 'content',
    title: 'Release note',
    workspace: '/repo',
    tags: ['release'],
    draft: false,
  })
  assert.equal(calls[5].headers.get('if-match'), 'etag-1')
  assert.equal(calls[6].method, 'DELETE')
  assert.equal(
    calls[6].url,
    'http://127.0.0.1:47200/api/v1/sessiongraph/vault/note%2Fone?scope=workspace&workspace=%2Frepo',
  )
  assert.equal(calls[6].headers.get('if-match'), 'etag-2')
  assert.deepEqual(calls[7].body, {
    scope: 'global',
    dry_run: true,
    prune_stale: true,
  })
  assert.equal(calls[7].headers.get('if-match'), 'etag-3')
  assert.deepEqual(calls[8].body, { action: 'vacuum', days: 30, max_mb: 64, dry_run: false })
  assert.equal(calls[8].url, 'http://127.0.0.1:47200/api/v1/sessiongraph/maintenance')
  assert.equal(calls[9].method, 'GET')
  assert.equal(calls[10].method, 'GET')
  assert.equal(calls[11].method, 'POST')
  assert.equal(calls[12].method, 'POST')
  assert.equal(calls[13].method, 'POST')
  for (const call of calls) {
    assert.equal(call.headers.get('x-flock-tool'), 'flock_memory')
    assert.equal(call.headers.get('x-flock-peer'), 'dsh')
  }

  const denied = createFlockToolDefinitions({
    fetchImpl: async () =>
      new Response('{"error":"admin or Raw gate required"}', {
        status: 403,
        headers: { 'content-type': 'application/json' },
      }),
  }).find((tool) => tool.name === 'flock_memory')!
  await assert.rejects(
    denied.execute({ action: 'vault_save', type: 'project', content: 'blocked' }, { agent: {} }),
    /Flock HTTP 403: admin or Raw gate required/,
  )
})

function mockScheduleTool(result: unknown = {}, status = 200) {
  const calls: Array<{ method: string; url: string; body: unknown; headers: Headers }> = []
  const tool = createFlockToolDefinitions({
    httpUrl: 'http://127.0.0.1:47200',
    peerId: 'dsh-scheduler',
    authToken: '',
    fetchImpl: async (input, init) => {
      init?.signal?.throwIfAborted()
      calls.push({
        method: init?.method ?? 'GET',
        url: String(input),
        body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined,
        headers: new Headers(init?.headers),
      })
      return Response.json(result, { status })
    },
  }).find((def) => def.name === 'flock_schedule')
  assert.ok(tool, 'flock_schedule must be registered on DSH tools')
  function assertRequest(method: string, suffix: string, body?: unknown) {
    assert.equal(calls.length, 1)
    const [call] = calls
    assert.equal(call.method, method)
    assert.equal(call.url, 'http://127.0.0.1:47200/api/v1/schedules' + suffix)
    assert.deepEqual(call.body, body)
    if (body !== undefined) assert.equal(call.headers.get('content-type'), 'application/json')
    assert.equal(call.headers.get('x-flock-tool'), 'flock_schedule')
    assert.equal(call.headers.get('x-flock-peer'), 'dsh-scheduler')
  }
  return { tool, calls, assertRequest }
}

test('flock_schedule exposes seven operations and renders the list response as JSON', async () => {
  const result = { schedules: [{ id: 'daily' }] }
  const { tool, assertRequest } = mockScheduleTool(result)
  assert.equal(tool.name, 'flock_schedule')
  assert.deepEqual(tool.parameters.required, ['operation'])
  assert.equal(tool.parameters.additionalProperties, false)
  assert.deepEqual((tool.parameters.properties.operation as { enum: string[] }).enum, [
    'create', 'list', 'get', 'update', 'delete', 'run_now', 'runs',
  ])
  const trigger = tool.parameters.properties.trigger as { properties: { timezone: { anyOf: unknown } } }
  assert.deepEqual(trigger.properties.timezone.anyOf, [{ type: 'string' }, { type: 'null' }])
  assert.deepEqual(tool.output.schema, { type: 'object', additionalProperties: true })
  const args = { operation: 'list' }
  const value = await tool.execute(args, {})
  assert.deepEqual(value, result)
  assert.deepEqual(tool.output.render(args, value), [{ type: 'text', text: JSON.stringify(result, null, 2) }])
  assertRequest('GET', '')
})

test('flock_schedule encodes ids for get, delete, run_now and runs with an optional limit', async () => {
  const id = ' daily/1 ?#% '
  const path = '/daily%2F1%20%3F%23%25'
  const schedule = { id: id.trim() }
  const run = { status: 'succeeded' }
  for (const [operation, method, suffix, result, limit] of [
    ['get', 'GET', '', { schedule, recent_runs: [run] }],
    ['delete', 'DELETE', '', { deleted: true, id: schedule.id }],
    ['run_now', 'POST', '/run', { schedule, run }],
    ['runs', 'GET', '/runs', { runs: [run] }],
    ['runs', 'GET', '/runs?limit=7', { runs: [run] }, 7],
  ] as const) {
    const { tool, assertRequest } = mockScheduleTool(result)
    assert.deepEqual(await tool.execute({ operation, id, limit }, {}), result)
    assertRequest(method, path + suffix)
  }
})

test('flock_schedule rejects invalid operations, missing ids and invalid run limits before fetch', async () => {
  const { tool, calls } = mockScheduleTool()
  await assert.rejects(tool.execute({}, {}), /operation must be a non-empty string/)
  await assert.rejects(tool.execute({ operation: 'pause' }, {}), /unsupported flock_schedule operation/)
  for (const operation of ['get', 'update', 'delete', 'run_now', 'runs']) {
    for (const id of [undefined, '  ']) {
      await assert.rejects(tool.execute({ operation, id }, {}), /id must be a non-empty string/)
    }
    for (const id of ['.', ' .. ']) {
      await assert.rejects(tool.execute({ operation, id }, {}), /id.*path segment/)
    }
  }
  for (const limit of [0, -1, 1.5, NaN, Infinity, Number.MAX_SAFE_INTEGER + 1, 1e20, '50', null]) {
    await assert.rejects(tool.execute({ operation: 'runs', id: 'daily', limit }, {}), /limit.*positive integer/)
  }
  assert.equal(calls.length, 0)
})

const createSchedule = {
  operation: 'create',
  name: 'Check build',
  prompt: 'Summarize the build',
  trigger: { kind: 'once', run_at_ms: 1_900_000_000_000 },
  targets: ['dsh'],
}

test('flock_schedule trims create fields, keeps enabled false and omits update-only clear flags', async () => {
  const result = { id: 'build', enabled: false }
  const { tool, assertRequest } = mockScheduleTool(result)
  const value = await tool.execute({
    ...createSchedule,
    name: ' Check build ',
    prompt: ' Summarize the build ',
    targets: [' dsh '],
    enabled: false,
    room_mode: 'reuse_bound_room',
    room_id: ' room-1 ',
    clear_room_id: true,
    default_cwd: ' /repo ',
    clear_default_cwd: true,
  }, {})
  assert.deepEqual(value, result)
  assertRequest('POST', '', {
    name: 'Check build',
    prompt: 'Summarize the build',
    trigger: createSchedule.trigger,
    targets: [{ peer_id: 'dsh', session_strategy: { kind: 'auto' } }],
    enabled: false,
    room_mode: 'reuse_bound_room',
    room_id: 'room-1',
    default_cwd: '/repo',
  })
})

test('flock_schedule keeps distinct sessions on one peer alongside new and automatic routes', async () => {
  const { tool, assertRequest } = mockScheduleTool()
  const pinned = (session_id: string, fallback_to_new: boolean) => ({
    peer_id: 'dsh',
    session_strategy: { kind: 'existing', session_id, fallback_to_new },
  })
  await tool.execute({
    ...createSchedule,
    targets: [
      pinned(' first ', true),
      pinned('second', false),
      { peer_id: ' antigravity ', session_strategy: { kind: 'new', title: ' Review ', cwd: ' /repo ' } },
      { peer_id: 'kimi', session_strategy: { kind: 'auto' } },
      { peer_id: 'grok', session_strategy: null },
      { peer_id: 'qoder' },
      { peer_id: 'zcode', session_strategy: 'auto' },
      'chatgpt',
    ],
  }, {})
  assertRequest('POST', '', {
    name: createSchedule.name,
    prompt: createSchedule.prompt,
    trigger: createSchedule.trigger,
    targets: [
      pinned('first', true),
      pinned('second', false),
      { peer_id: 'antigravity', session_strategy: { kind: 'new', title: 'Review', cwd: '/repo' } },
      ...['kimi', 'grok', 'qoder', 'zcode', 'chatgpt'].map((peer_id) => ({
        peer_id, session_strategy: { kind: 'auto' },
      })),
    ],
  })
})

test('flock_schedule rejects malformed routes without dropping or redirecting any target', async () => {
  const { tool, calls } = mockScheduleTool()
  const route = (session_strategy: unknown) => ({ peer_id: 'dsh', session_strategy })
  for (const [target, error] of [
    [null, /targets\[1\].*object/],
    [[], /targets\[1\].*object/],
    ['  ', /peer_id/],
    [{}, /peer_id/],
    [{ peer_id: ' ' }, /peer_id/],
    [route('existing'), /session_strategy/],
    [route({}), /session_strategy.kind/],
    [route({ kind: 'unknown', session_id: 'first' }), /session_strategy.kind/],
    [route({ kind: 'existing' }), /session_id/],
    [route({ kind: 'existing', session_id: '  ' }), /session_id/],
    [route({ kind: 'existing', session_id: 'first', fallback_to_new: 'false' }), /fallback_to_new.*boolean/],
    [route({ kind: 'new', cwd: 1 }), /cwd/],
  ] as const) {
    await assert.rejects(tool.execute({ ...createSchedule, targets: ['kimi', target] }, {}), error)
  }
  assert.equal(calls.length, 0)
})

test('flock_schedule accepts the minimum interval and requires safe integer times', async () => {
  const { tool, assertRequest } = mockScheduleTool()
  for (const invalid of [undefined, '10', 10.5, NaN, Infinity, Number.MAX_SAFE_INTEGER + 1, 1e20, null]) {
    await assert.rejects(
      tool.execute({ ...createSchedule, trigger: { kind: 'once', run_at_ms: invalid } }, {}),
      /run_at_ms.*integer/,
    )
    await assert.rejects(
      tool.execute({ ...createSchedule, trigger: { kind: 'interval', every_secs: invalid } }, {}),
      /every_secs.*integer.*10/,
    )
  }
  await assert.rejects(
    tool.execute({ ...createSchedule, trigger: { kind: 'interval', every_secs: 9 } }, {}),
    /every_secs.*10/,
  )
  const trigger = { kind: 'interval', every_secs: 10 }
  await tool.execute({ ...createSchedule, trigger, room_mode: 'new_room_per_run' }, {})
  assertRequest('POST', '', {
    name: createSchedule.name,
    prompt: createSchedule.prompt,
    trigger,
    targets: [{ peer_id: 'dsh', session_strategy: { kind: 'auto' } }],
    room_mode: 'new_room_per_run',
  })
})

test('flock_schedule trims five-field cron expressions and preserves null versus omitted timezone', async () => {
  const expr = '30  9 * * 1-5'
  for (const timezone of ['UTC', '+08:00', '-05:00', 'local', null, undefined]) {
    const { tool, assertRequest } = mockScheduleTool()
    const zone = typeof timezone === 'string' ? ` ${timezone} ` : timezone
    await tool.execute({
      ...createSchedule,
      trigger: { kind: 'cron', expr: ` ${expr} `, ...(zone === undefined ? {} : { timezone: zone }) },
    }, {})
    assertRequest('POST', '', {
      name: createSchedule.name,
      prompt: createSchedule.prompt,
      trigger: { kind: 'cron', expr, ...(timezone === undefined ? {} : { timezone }) },
      targets: [{ peer_id: 'dsh', session_strategy: { kind: 'auto' } }],
    })
  }
})

test('flock_schedule validates required create fields, booleans, room mode and cron inputs locally', async () => {
  const { tool, calls } = mockScheduleTool()
  for (const [invalid, error] of [
    [{ name: undefined }, /name/],
    [{ name: ' ' }, /name/],
    [{ prompt: undefined }, /prompt/],
    [{ prompt: ' ' }, /prompt/],
    [{ targets: undefined }, /targets/],
    [{ targets: 'dsh' }, /targets/],
    [{ targets: [] }, /targets/],
    [{ enabled: 'false' }, /enabled.*boolean/],
    [{ enabled: null }, /enabled.*boolean/],
    [{ room_mode: 'new' }, /room_mode/],
    [{ room_id: '   ' }, /room_id.*non-empty/],
    [{ default_cwd: '   ' }, /default_cwd.*non-empty/],
    [{ trigger: undefined }, /trigger.*object/],
    [{ trigger: [] }, /trigger.*object/],
    [{ trigger: 'once' }, /trigger.*object/],
    [{ trigger: { kind: 'other' } }, /trigger.kind/],
    [{ trigger: { kind: 'cron', expr: ' ' } }, /expr/],
    [{ trigger: { kind: 'cron', expr: '1 2 3 4' } }, /expr.*5/],
    [{ trigger: { kind: 'cron', expr: '1 2 3 4 5 6' } }, /expr.*5/],
    [{ trigger: { kind: 'cron', expr: '* * * * *', timezone: ' ' } }, /timezone/],
    [{ trigger: { kind: 'cron', expr: '* * * * *', timezone: 8 } }, /timezone/],
  ] as const) {
    await assert.rejects(tool.execute({ ...createSchedule, ...invalid }, {}), error)
  }
  assert.equal(calls.length, 0)
})

test('flock_schedule patches only supplied fields and preserves explicit false and clear flags', async () => {
  const args = { operation: 'update', id: ' task/#1 ' }
  const path = '/task%2F%231'
  for (const patch of [
    { enabled: false },
    { clear_room_id: true, clear_default_cwd: true },
    { room_id: 'room-1', clear_room_id: false, default_cwd: '/repo', clear_default_cwd: false },
  ]) {
    const { tool, assertRequest } = mockScheduleTool(patch)
    assert.deepEqual(await tool.execute({ ...args, ...patch }, {}), patch)
    assertRequest('PATCH', path, patch)
  }

  const { tool, assertRequest } = mockScheduleTool()
  const trigger = { kind: 'interval', every_secs: 120 }
  const targets = [
    { peer_id: 'dsh', session_strategy: { kind: 'existing', session_id: 'first' } },
    { peer_id: 'dsh', session_strategy: { kind: 'new' } },
  ]
  await tool.execute({
    ...args,
    name: ' Updated ',
    prompt: ' Run again ',
    enabled: true,
    trigger,
    targets,
    room_mode: 'new_room_per_run',
  }, {})
  assertRequest('PATCH', path, {
    name: 'Updated',
    prompt: 'Run again',
    enabled: true,
    trigger,
    targets,
    room_mode: 'new_room_per_run',
  })
})

test('flock_schedule rejects empty, conflicting or malformed patches before fetch', async () => {
  const { tool, calls } = mockScheduleTool()
  for (const [patch, error] of [
    [{}, /update.*at least one/],
    [{ limit: 10 }, /update.*at least one/],
    [{ room_id: 'room-1', clear_room_id: true }, /room_id.*clear_room_id/],
    [{ default_cwd: '/repo', clear_default_cwd: true }, /default_cwd.*clear_default_cwd/],
    [{ clear_room_id: 0 }, /clear_room_id.*boolean/],
    [{ clear_default_cwd: 'true' }, /clear_default_cwd.*boolean/],
    [{ enabled: 1 }, /enabled.*boolean/],
    [{ targets: [] }, /targets/],
    [{ prompt: ' ' }, /prompt/],
    [{ name: null }, /name/],
    [{ trigger: { kind: 'interval', every_secs: 2 } }, /every_secs/],
    [{ room_mode: 'reuse' }, /room_mode/],
  ] as const) {
    await assert.rejects(tool.execute({ operation: 'update', id: 'task', ...patch }, {}), error)
  }
  assert.equal(calls.length, 0)
})

test('flock_schedule propagates the reason for an already-aborted request', async () => {
  const { tool, calls } = mockScheduleTool()
  const reason = new Error('Schedule request cancelled')
  const signal = AbortSignal.abort(reason)
  await assert.rejects(tool.execute({ operation: 'list' }, { signal }), (error) => error === reason)
  assert.equal(calls.length, 0)
})

test('flock_schedule propagates structured client errors and keeps server error bodies private', async () => {
  const missing = mockScheduleTool({ detail: 'schedule missing' }, 404)
  await assert.rejects(
    missing.tool.execute({ operation: 'get', id: 'missing' }, {}),
    { message: 'Flock HTTP 404: schedule missing' },
  )
  const unavailable = mockScheduleTool({ error: 'internal details' }, 503)
  await assert.rejects(
    unavailable.tool.execute({ operation: 'run_now', id: 'daily' }, {}),
    { message: 'Flock HTTP 503' },
  )
})

test('flock_worktree forwards all operations and preserves explicit false flags', async () => {
  const calls: Array<{
    method: string
    url: string
    body: unknown
    headers: Headers
  }> = []
  const defs = createFlockToolDefinitions({
    httpUrl: 'http://127.0.0.1:47200',
    peerId: 'dsh',
    fetchImpl: async (input, init) => {
      calls.push({
        method: init?.method ?? 'GET',
        url: String(input),
        body: typeof init?.body === 'string' && init.body ? JSON.parse(init.body) : null,
        headers: new Headers(init?.headers),
      })
      return new Response('{"ok":true}', {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    },
  })
  const worktree = defs.find((tool) => tool.name === 'flock_worktree')!

  await worktree.execute(
    {
      operation: 'create',
      repo_root: '/repo',
      name: 'feature one',
      branch: 'feature/one',
      base_ref: 'main',
      path: '/tmp/feature-one',
      sparse_paths: ['src', 'tests'],
      artifact_mode: 'cow',
      no_artifacts: false,
      ttl_secs: 3600,
      room_id: 'room-1',
      goal_id: 'goal-1',
      session_id: 'session-1',
    },
    { agent: {} },
  )
  await worktree.execute(
    { operation: 'list', repo_root: '/repo', room_id: 'room-1', goal_id: 'goal-1' },
    { agent: {} },
  )
  await worktree.execute({ operation: 'status', id: 'wt/name', repo_root: '/repo' }, { agent: {} })
  await worktree.execute(
    { operation: 'merge', id: 'wt/merge', repo_root: '/repo', into_branch: 'main', ff_only: false },
    { agent: {} },
  )
  await worktree.execute(
    { operation: 'remove', id: 'wt/remove', repo_root: '/repo', force: false, keep_branch: false },
    { agent: {} },
  )
  await worktree.execute(
    { operation: 'gc', repo_root: '/repo', dry_run: false, ttl_secs: 7200, merged_only: false },
    { agent: {} },
  )

  assert.deepEqual(calls[0].body, {
    repo_root: '/repo',
    name: 'feature one',
    branch: 'feature/one',
    base_ref: 'main',
    path: '/tmp/feature-one',
    sparse_paths: ['src', 'tests'],
    artifact_mode: 'cow',
    no_artifacts: false,
    ttl_secs: 3600,
    room_id: 'room-1',
    goal_id: 'goal-1',
    session_id: 'session-1',
  })
  assert.equal(calls[0].method, 'POST')
  assert.equal(calls[0].url, 'http://127.0.0.1:47200/api/v1/worktrees')
  assert.equal(
    calls[1].url,
    'http://127.0.0.1:47200/api/v1/worktrees?repo_root=%2Frepo&room_id=room-1&goal_id=goal-1',
  )
  assert.equal(calls[1].method, 'GET')
  assert.equal(calls[2].url, 'http://127.0.0.1:47200/api/v1/worktrees/wt%2Fname?repo_root=%2Frepo')
  assert.deepEqual(calls[3].body, { ff_only: false, into_branch: 'main' })
  assert.equal(
    calls[3].url,
    'http://127.0.0.1:47200/api/v1/worktrees/wt%2Fmerge/merge?repo_root=%2Frepo',
  )
  assert.equal(
    calls[4].url,
    'http://127.0.0.1:47200/api/v1/worktrees/wt%2Fremove?repo_root=%2Frepo&force=false&keep_branch=false',
  )
  assert.deepEqual(calls[5].body, {
    repo_root: '/repo',
    dry_run: false,
    ttl_secs: 7200,
    merged_only: false,
  })
  assert.equal(calls[5].url, 'http://127.0.0.1:47200/api/v1/worktrees/gc')
  for (const call of calls) {
    assert.equal(call.headers.get('x-flock-tool'), 'flock_worktree')
    assert.equal(call.headers.get('x-flock-peer'), 'dsh')
  }

  const conflict = createFlockToolDefinitions({
    fetchImpl: async () =>
      new Response('{"error":"worktree is dirty and has unmerged commits"}', {
        status: 409,
        headers: { 'content-type': 'application/json' },
      }),
  }).find((tool) => tool.name === 'flock_worktree')!
  await assert.rejects(
    conflict.execute({ operation: 'remove', id: 'wt-1' }, { agent: {} }),
    /Flock HTTP 409: worktree is dirty and has unmerged commits.*force: true/,
  )
})

test('tool errors retain structured details and memory aliases reach REST payloads', async () => {
  const memory = createFlockToolDefinitions({
    fetchImpl: async () =>
      new Response('{"error":"invalid vault query"}', {
        status: 400,
        headers: { 'content-type': 'application/json' },
      }),
  }).find((tool) => tool.name === 'flock_memory')!
  await assert.rejects(
    memory.execute({ action: 'context' }, { agent: {} }),
    /Flock HTTP 400: invalid vault query/,
  )

  const missing = createFlockToolDefinitions({
    fetchImpl: async () =>
      new Response('{"message":"worktree missing"}', {
        status: 404,
        headers: { 'content-type': 'application/json' },
      }),
  }).find((tool) => tool.name === 'flock_worktree')!
  await assert.rejects(
    missing.execute({ operation: 'status', id: 'wt-404' }, { agent: {} }),
    /Flock HTTP 404: worktree missing/,
  )

  const conflict = createFlockToolDefinitions({
    fetchImpl: async () =>
      new Response('worktree is dirty', { status: 409, headers: { 'content-type': 'text/plain' } }),
  }).find((tool) => tool.name === 'flock_worktree')!
  await assert.rejects(
    conflict.execute({ operation: 'remove', id: 'wt-dirty' }, { agent: {} }),
    /Flock HTTP 409: worktree is dirty.*force: true/,
  )

  const bodies: unknown[] = []
  const defs = createFlockToolDefinitions({
    fetchImpl: async (_input, init) => {
      bodies.push(typeof init?.body === 'string' ? JSON.parse(init.body) : null)
      return new Response('{"ok":true}', {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    },
  })
  const memoryWithAliases = defs.find((tool) => tool.name === 'flock_memory')!
  await memoryWithAliases.execute(
    { action: 'vault_save', type: 'project', content: 'draft note', is_draft: true },
    { agent: {} },
  )
  await memoryWithAliases.execute(
    { action: 'vault_consolidate', prune_stale_drafts: true },
    { agent: {} },
  )

  assert.deepEqual(bodies, [
    { scope: 'global', type: 'project', content: 'draft note', draft: true },
    { prune_stale: true },
  ])
  const properties = memoryWithAliases.parameters.properties as Record<string, Record<string, unknown>>
  assert.equal(properties.is_draft.type, 'boolean')
  assert.equal(properties.prune_stale_drafts.type, 'boolean')
  assert.match(String(properties.maintenance_action.description), /quick_check.*vacuum.*prune.*prune_drafts/)
})

test('flock_workspace forwards preview, seed, status, diff, storage, and cleanup with DSH headers', async () => {
  const calls: Array<{
    method: string
    url: string
    body: unknown
    tool: string | null
    peer: string | null
  }> = []
  const fakeFetch: typeof fetch = async (input, init) => {
    const url = typeof input === 'string' ? input : input.toString()
    const method = init?.method ?? 'GET'
    const headers = new Headers(init?.headers)
    const body = typeof init?.body === 'string' && init.body ? JSON.parse(init.body) : null
    calls.push({
      method,
      url,
      body,
      tool: headers.get('x-flock-tool'),
      peer: headers.get('x-flock-peer'),
    })
    if (method === 'GET' && url.endsWith('/api/v1/workspaces/projections')) {
      return new Response(
        JSON.stringify([{ id: 'proj-1', status: 'ready' }]),
        { status: 200, headers: { 'content-type': 'application/json' } },
      )
    }
    return new Response(JSON.stringify({ ok: true }), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  }
  const defs = createFlockToolDefinitions({
    httpUrl: 'http://127.0.0.1:47200',
    peerId: 'dsh',
    authToken: 'test-token',
    fetchImpl: fakeFetch,
  })
  const ws = defs.find((d) => d.name === 'flock_workspace')!
  assert.ok(ws, 'flock_workspace must be registered on DSH tools')

  await ws.execute(
    { operation: 'preview', workspace_path: '/tmp/repo', projection_id: 'proj-1' },
    { agent: {} } as never,
  )
  await ws.execute(
    {
      operation: 'seed',
      workspace_path: '/tmp/repo',
      peer_hub_id: 'hub-worker',
      projection_id: 'proj-1',
      confirmed: true,
      init_git_baseline: false,
    },
    { agent: {} } as never,
  )
  const listRes = (await ws.execute({ operation: 'status' }, { agent: {} } as never)) as {
    projections: Array<{ id: string }>
  }
  assert.equal(listRes.projections[0].id, 'proj-1')
  const singleRes = (await ws.execute(
    { operation: 'status', projection_id: 'proj-1' },
    { agent: {} } as never,
  )) as { id: string }
  assert.equal(singleRes.id, 'proj-1')
  await assert.rejects(
    ws.execute({ operation: 'status', projection_id: 'proj-missing' }, { agent: {} } as never),
    /unknown workspace projection 'proj-missing'/,
  )
  await ws.execute(
    { operation: 'diff', projection_id: 'proj-1', refresh: true },
    { agent: {} } as never,
  )
  await ws.execute({ operation: 'storage' }, { agent: {} } as never)
  await ws.execute({ operation: 'cleanup', projection_id: 'proj-1' }, { agent: {} } as never)
  await ws.execute({ operation: 'cleanup', gc_only: true }, { agent: {} } as never)
  await ws.execute({ operation: 'cleanup' }, { agent: {} } as never)

  assert.equal(calls[0].method, 'POST')
  assert.equal(calls[0].url, 'http://127.0.0.1:47200/api/v1/workspaces/projections/preview')
  assert.equal(calls[1].method, 'POST')
  assert.equal(calls[1].url, 'http://127.0.0.1:47200/api/v1/workspaces/projections/seed')
  assert.equal((calls[1].body as Record<string, unknown>).confirmed, true)
  assert.equal((calls[1].body as Record<string, unknown>).init_git_baseline, false)
  assert.equal(calls[5].url, 'http://127.0.0.1:47200/api/v1/workspaces/projections/proj-1/diff?refresh=true')
  assert.equal(calls[6].url, 'http://127.0.0.1:47200/api/v1/workspaces/storage')
  assert.equal(calls[7].method, 'DELETE')
  assert.equal(calls[7].url, 'http://127.0.0.1:47200/api/v1/workspaces/projections/proj-1')
  assert.equal(calls[8].method, 'POST')
  assert.equal(calls[8].url, 'http://127.0.0.1:47200/api/v1/workspaces/storage/gc')
  assert.equal(calls[9].url, 'http://127.0.0.1:47200/api/v1/workspaces/storage/gc')
  for (const call of calls) {
    assert.equal(call.tool, 'flock_workspace')
    assert.equal(call.peer, 'dsh')
  }
})

test('bridge regression: a queued room never owns a local approval', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost()
  apply(host.ctx, { wsUrl: server.wsUrl })
  try {
    await waitFor(() => server.receivedWs.some(m => m.type === 'hello'), 3000, 'hello')
    const agent = { session: { id: 'local' } }
    host.emitStream({ agent, frame: { type: 'start' } })
    const reply = await server.sendRpc('queue', 'inject_prompt', {
      session_id: 'local', room_id: 'next', text: 'queued',
    })
    assert.equal(reply.ok, true)
    await host.runWaterfall('approval/request', { agent }, async () => true)
    await host.runWaterfall('user-questions/request', { agent }, async () => true)
    await server.sendRpc('barrier', 'list_sessions', {})
    assert.equal(server.receivedWs.some(m => m.type === 'approval_blocked'), false)
    host.emitStream({ agent, frame: { type: 'end' } })
    host.emitStream({ agent, frame: { type: 'start' } })
    host.emitStream({ agent, frame: { type: 'end' } })
    await waitFor(() => server.receivedWs.some(m => m.type === 'turn_completed' && m.room_id === 'next'),
      2000, 'queued room binding')
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('bridge regression: use the selected workspace and finish a late tool result once', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost({ initialWorkspaces: [{ id: 'selected', path: '/actual', title: 'selected' }] })
  apply(host.ctx, { wsUrl: server.wsUrl, toolStepEndFallbackMs: 30 })
  try {
    await waitFor(() => server.receivedWs.some(m => m.type === 'hello'), 3000, 'hello')
    const created = await server.sendRpc('create', 'create_session', { workspace_id: 'selected', cwd: '/ignored' })
    assert.equal((created.result as Record<string, unknown>).workspace_path, '/actual')
    const agent = { session: { id: 'late' } }
    await server.sendRpc('inject', 'inject_prompt', { session_id: 'late', room_id: 'pending', text: 'hello' })
    host.emitStream({ agent, frame: { type: 'start' } })
    host.emitStream({ agent, frame: { type: 'chunk', chunk: { type: 'tool-call', callId: 'one' } } })
    host.emitStream({ agent, frame: { type: 'end' } })
    host.emitEvent('api-session/status', 'late', false)
    host.emitStream({ agent, frame: { type: 'chunk', chunk: { type: 'tool-result', callId: 'one' } } })
    await waitFor(() => server.receivedWs.some(m => m.run_state === 'idle' && m.session_id === 'late'),
      2000, 'idle after final tool result')
    assert.equal(server.receivedWs.filter(m => m.type === 'turn_completed' && m.room_id === 'pending').length, 1)
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('bridge regression: stop during upgrade does not leave an unhandled socket error', async () => {
  const server = await startMockFlockServer()
  const client = new FlockWsClient({ url: server.wsUrl })
  try {
    client.start()
    client.stop()
    await new Promise<void>(resolve => setImmediate(resolve))
    assert.equal(client.connected, false)
  } finally {
    await server.close()
  }
})

test('bridge regression: malformed frames and late RPC replies stay off the new socket', async () => {
  const server = await startMockFlockServer()
  let resolveCall!: () => void
  let calls = 0
  const pending = new Promise<void>(resolve => { resolveCall = resolve })
  const client = new FlockWsClient({
    url: server.wsUrl, initialBackoffMs: 50,
    onRpcRequest: async () => { calls++; await pending; return 'ok' },
  })
  try {
    client.start()
    await waitFor(() => client.connected && server.sockets.size === 1, 3000, 'first connection')
    const [first] = server.sockets
    for (const invalid of [null, [], {}, { type: 'rpc_request', id: 'incomplete' }]) {
      first.send(JSON.stringify(invalid))
    }
    first.send(JSON.stringify({ type: 'rpc_request', id: 'old', method: 'list_sessions' }))
    await waitFor(() => calls > 0, 2000, 'pending RPC')
    assert.equal(calls, 1)
    first.terminate()
    await waitFor(() => client.connected && server.receivedWs.filter(m => m.type === 'hello').length === 2,
      3000, 'reconnect')
    resolveCall()
    const [second] = server.sockets
    second.send(JSON.stringify({ type: 'ping', ts: 42 }))
    await waitFor(() => server.receivedWs.some(m => m.type === 'pong' && m.ts === 42), 2000, 'pong')
    assert.equal(server.receivedWs.some(m => m.type === 'rpc_response' && m.id === 'old'), false)
  } finally {
    resolveCall()
    client.stop()
    await server.close()
  }
})

test('bridge regression: stalled upgrades are retried', async () => {
  const http = createServer()
  let attempts = 0
  http.on('request', () => { attempts++ })
  await new Promise<void>(resolve => http.listen(0, '127.0.0.1', resolve))
  const addr = http.address()
  assert.ok(addr && typeof addr === 'object')
  const client = new FlockWsClient({
    url: 'ws://127.0.0.1:' + addr.port, handshakeTimeoutMs: 100, initialBackoffMs: 50,
  })
  try {
    client.start()
    await waitFor(() => attempts >= 2, 2500, 'upgrade retry')
  } finally {
    client.stop()
    http.closeAllConnections()
    await new Promise<void>(resolve => http.close(() => resolve()))
  }
})

test('bridge regression: configured peer filters its own inbox and HTTP failures stay private', async () => {
  let url = ''
  const tools = createFlockToolDefinitions({
    peerId: 'custom',
    fetchImpl: async input => {
      url = String(input)
      return new Response('private diagnostic', { status: 503, statusText: 'private details' })
    },
  })
  const wait = tools.find(t => t.name === 'flock_wait_inbox')!
  await assert.rejects(wait.execute({ room_id: 'private-room' }, {}), { message: 'Flock HTTP 503' })
  assert.equal(new URL(url).searchParams.get('exclude_peer'), 'custom')
  await assert.rejects(wait.execute({ room_id: 'room', peer_id: 'other' }, {}))
  assert.equal(new URL(url).searchParams.get('exclude_peer'), 'other')
  const bad = createFlockToolDefinitions({ fetchImpl: async () => new Response('private diagnostic') })
  await assert.rejects(bad.find(t => t.name === 'flock_roster')!.execute({}, {}),
    { message: 'Flock HTTP 200 returned malformed JSON' })
  const offline = createFlockToolDefinitions({ fetchImpl: async input => { throw new Error(String(input)) } })
  await assert.rejects(offline.find(t => t.name === 'flock_roster')!.execute({}, {}),
    { message: 'Flock HTTP transport failed' })
})

test('bridge regression: built and source SessionGraph schemas and request bodies agree', async () => {
  const built = await import('../lib/tools.js')
  const args = { operation: 'recall', mode: 'cards', around_seq: 7, start_seq: 1, end_seq: 9,
    before_seq: 10, window_turns: 2, fold_tools: false, max_chars: 800, has_errors: true, file: 'main.ts' }
  const parameters = []
  for (const make of [createFlockToolDefinitions, built.createFlockToolDefinitions]) {
    let body: unknown
    const tools = make({ fetchImpl: async (_input, init) => {
      body = JSON.parse(String(init?.body))
      return new Response('{}')
    } })
    const tool = tools.find(t => t.name === 'flock_sessiongraph')!
    parameters.push(tool.parameters)
    await tool.execute(args, {})
    assert.deepEqual(body, args)
  }
  assert.deepEqual(parameters[0], parameters[1])
})

test('injected DSH turns retain their parent, native answer and usage after tool sends in other channels', async () => {
  const server = await startMockFlockServer()
  const host = createMockHost()
  apply(host.ctx, { wsUrl: server.wsUrl, httpUrl: server.httpUrl })
  try {
    await waitFor(() => server.receivedWs.some(m => m.type === 'hello'), 3_000, 'hello')
    const send = host.registeredTools.get('flock_send')!.def
    const history = host.registeredTools.get('flock_room_history')!.def
    const wait = host.registeredTools.get('flock_wait_inbox')!.def
    for (const id of ['A', 'B']) {
      const rpc = await server.sendRpc('rpc-' + id, 'inject_prompt', {
        session_id: id, request_id: 'turn-' + id, message_id: 'parent-' + id,
        channel_id: 'sub-' + id, room_id: 'source', text: 'Review',
      })
      assert.equal(rpc.ok, true)
      const agent = { session: { id } }
      host.emitStream({ agent, frame: { type: 'start' } })
      await send.execute({
        room_id: 'room-9', channel_id: 'other', targets: [{ peer_id: 'human' }],
        content: 'progress', attachments: [{ name: 'note.txt', text: 'review' }],
      }, { agent })
    }
    const posted = server.httpRequests.filter(r => r.method === 'POST' && r.url.endsWith('/room-9/messages'))
    assert.equal(posted.length, 2)
    for (const req of posted) {
      const body = req.body as Record<string, unknown>
      assert.equal(body.channel_id, 'other')
      assert.deepEqual(body.attachments, [{ name: 'note.txt', text: 'review' }])
    }
    for (const id of ['B', 'A']) {
      const agent = { session: { id } }
      host.emitStream({ agent, frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'final ' + id } } })
      host.emitStream({ agent, frame: { type: 'chunk', chunk: {
        type: 'finish', usage: { inputTokens: 7, outputTokens: id === 'A' ? 11 : 22 },
      } } })
      host.emitStream({ agent, frame: { type: 'end' } })
      const message = await waitFor(
        () => server.receivedWs.find(m => m.type === 'turn_completed' && m.session_id === id),
        2_000, 'completion ' + id,
      )
      assert.equal(message.room_id, 'source')
      assert.equal(message.request_id, 'turn-' + id)
      assert.equal(message.message_id, 'parent-' + id)
      assert.equal(message.content, 'final ' + id)
      assert.equal((message.token_usage as Record<string, unknown>).total_tokens, id === 'A' ? 18 : 29)
      const delta = server.receivedWs.find(m => m.type === 'stream_delta' && m.session_id === id)
      assert.equal(delta?.room_id, 'source')
      assert.equal(delta?.message_id, 'parent-' + id)
      assert.equal(delta?.request_id, 'turn-' + id)
    }
    const agent = { session: { id: 'A' } }
    await history.execute({ room_id: 'room-9', channel_id: 'sub-A' }, { agent })
    await wait.execute({ room_id: 'room-9', channel_id: 'sub-A' }, { agent })
    assert.ok(server.httpRequests.some(r => r.url.includes('/messages?channel_id=sub-A')))
    assert.ok(server.httpRequests.some(r => r.url.includes('/wait?channel_id=sub-A') && r.url.includes('session_id=A')))
  } finally {
    host.disposeAll()
    await server.close()
  }
})

test('fast terminal events before the prompt ACK leave DSH idle and release the injected parent', async () => {
  const server = await startMockFlockServer()
  const sessions = ['done', 'failed'].map(sessionId => ({ sessionId, title: sessionId, updatedAt: 1700000100 }))
  const host = createMockHost({
    sessions,
    onPrompt: ({ sessionId }) => {
      const agent = { session: { id: String(sessionId) } }
      if (sessionId === 'failed') {
        host.emitStream({ agent, frame: { type: 'error', error: 'early failure' } })
      } else {
        host.emitStream({ agent, frame: { type: 'start' } })
        host.emitStream({ agent, frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'ready' } } })
        host.emitStream({ agent, frame: { type: 'end' } })
      }
    },
  })
  apply(host.ctx, { wsUrl: server.wsUrl, httpUrl: server.httpUrl })
  try {
    await waitFor(() => server.receivedWs.some(m => m.type === 'hello'), 3_000, 'hello')
    for (const { sessionId } of sessions) {
      const ack = await server.sendRpc('inject-' + sessionId, 'inject_prompt', {
        session_id: sessionId, request_id: 'turn-' + sessionId, message_id: 'parent-' + sessionId,
        room_id: 'source', text: 'Review',
      })
      assert.equal(ack.ok, true)
    }
    const list = await server.sendRpc('after-ack', 'list_sessions', {})
    const states = list.result as Array<{ run_state: string }>
    assert.deepEqual(states.map(s => s.run_state), ['idle', 'idle'])
    assert.ok(server.receivedWs.some(m => m.type === 'session_state_changed' &&
      m.failed_request_id === 'turn-failed' && m.run_state === 'idle'))
    assert.deepEqual(server.receivedWs.filter(m => m.type === 'turn_completed').map(m => m.request_id), ['turn-done'])
    const agent = { session: { id: 'failed' } }
    host.emitStream({ agent, frame: { type: 'start' } })
    host.emitStream({ agent, frame: { type: 'chunk', chunk: { type: 'text-delta', text: 'private' } } })
    host.emitStream({ agent, frame: { type: 'end' } })
    await server.sendRpc('after-local', 'list_sessions', {})
    assert.equal(server.receivedWs.some(m => m.delta === 'private' || m.content === 'private'), false)
  } finally {
    host.disposeAll()
    await server.close()
  }
})
