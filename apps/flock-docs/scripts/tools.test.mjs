import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8');
const hub = read('../../../crates/flock-hub/src/mcp.rs');
const tools = Array.from(
  hub.matchAll(/#\[tool\([\s\S]*?\)\]\s+(?:pub )?async fn (flock_\w+)\(/g),
  ([, name]) => name,
).sort();

function examples(locale, slug) {
  const page = read(`../content/docs/${locale}/tools/${slug}.mdx`);
  return Array.from(page.matchAll(/^```json\r?\n([\s\S]*?)^```/gm), ([, json]) => JSON.parse(json));
}

for (const locale of ['zh', 'en']) {
  test(`${locale} documents every Hub tool once with a gate and a purpose`, () => {
    assert.ok(tools.length, 'No Hub tool declarations found');
    const page = read(`../content/docs/${locale}/tools/overview.mdx`);
    const rows = [...page.matchAll(/^\|[^|]+\|\s*`(flock_\w+)`\s*\|([^|]*)\|([^|]*)\|$/gm)];
    assert.deepEqual(rows.map(([, name]) => name).sort(), tools);
    for (const [, name, gate, purpose] of rows) {
      assert.ok(gate.trim() && purpose.trim(), `Missing gate or purpose for ${name}`);
    }
    assert.match(page, new RegExp(`^title: .*\\b${tools.length}\\b`, 'm'));
  });

  test(`${locale} shows a scheduled delivery, a run lookup and a room approval`, () => {
    const calls = examples(locale, 'schedules-and-approvals');
    const create = calls.find((call) => call.operation === 'create');
    assert.ok(create.name && create.prompt && create.trigger.timezone);
    assert.equal(create.trigger.expr.split(/\s+/).length, 5);
    assert.ok(create.targets.some((route) => route.peer_id && route.session_strategy.kind));
    assert.ok(calls.some((call) => call.operation === 'runs' && call.id));
    assert.ok(calls.some((call) => call.room_id && call.title && call.detail));
  });

  test(`${locale} Goal example includes the required task instructions and a bounded loop`, () => {
    const goal = examples(locale, 'goal-dag').find((call) => call.operation === 'create');
    assert.ok(goal.title && goal.description && goal.workspace_path);
    assert.ok(goal.tasks.every((task) => task.key && task.instruction && task.assignee_peer));
    assert.ok(goal.tasks.some((task) => task.loop?.enabled && task.loop.max_rounds > 0));
  });
}
