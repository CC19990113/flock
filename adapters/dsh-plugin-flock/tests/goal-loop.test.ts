import assert from 'node:assert/strict'
import test from 'node:test'
import { createFlockToolDefinitions } from '../src/tools.ts'

test('loop configuration and attempt-scoped handoff reach the Goal API', async () => {
  const requests: Array<{ url: string; body: Record<string, unknown> }> = []
  const tools = createFlockToolDefinitions({
    httpUrl: 'http://127.0.0.1:47200',
    authToken: '',
    fetchImpl: async (url, init) => {
      requests.push({ url: String(url), body: JSON.parse(String(init?.body)) })
      return Response.json({ ok: true })
    },
  })
  const goal = tools.find((tool) => tool.name === 'flock_goal')!
  const context = { agent: {} } as never
  const tasks = [{ key: 'work', assignee_peer: 'dsh', instruction: 'Check', loop: { enabled: true, max_rounds: 2 } }]
  await goal.execute({ operation: 'create', title: 'Loop', description: 'Check', workspace_path: '/project', tasks }, context)
  await goal.execute({ operation: 'report', task_id: 'work-attempt-2', status: 'continue', handoff: 'Review' }, context)
  assert.deepEqual(requests[0].body.tasks, tasks)
  assert.ok(requests[1].url.endsWith('/tasks/work-attempt-2/report'))
  assert.equal(requests[1].body.status, 'continue')
  assert.equal(requests[1].body.handoff, 'Review')
})
