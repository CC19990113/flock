import { expect, test } from "../shared/desktop";
import { peer, room, goal, status, message } from "../../tests/ui/shared/data";

test.use({ viewport: { width: 1240, height: 810 } });
test.beforeEach(async ({ desktop }) => {
  const agents = [peer, { ...peer, id: "reviewer", display_name: "Reviewer" }, { ...peer, id: "another", display_name: "Another" }];
  let current = { ...room, members: [peer.id, "reviewer"], default_cwd: "C:/Users/cc/Desktop/flock" };
  desktop.http.set("GET /api/v1/rooms/room-a/messages", () => ({ json: [message, {
    ...message, id: "second", from_peer: "reviewer", content: "Reviewed", reply_to: message.id, created_at: message.created_at + 1,
  }] }));
  desktop.http.set("GET /api/v1/rooms", () => ({ json: [current] }));
  desktop.http.set("PATCH /api/v1/rooms/room-a", (_, body) => {
    current = { ...current, ...JSON.parse(body!) };
    return { json: current };
  });
  desktop.http.set("GET /api/v1/status", () => ({ json: { ...status, peers: agents } }));
  desktop.http.set("GET /api/v1/peers", () => ({ json: agents }));
  for (const agent of agents) {
    desktop.http.set("GET /api/v1/peers/" + agent.id + "/sessions", () => ({ json: [] }));
    desktop.http.set("GET /api/v1/peers/" + agent.id + "/models", () => ({ json: {
      peer_id: agent.id, harness_kind: "chatgpt", supports_model_override: true, models: [{id:"small", label:"Small"}],
    } }));
  }
  desktop.http.set("GET /api/v1/rooms/room-a/usage", () => ({ json: { room_id: room.id, message_count: 0,
    input_tokens: 0, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, total_tokens: 0, estimated_count: 0, by_peer: {} } }));
  desktop.http.set("GET /api/v1/github/reminders", () => ({ json: { items: [] } }));
  desktop.native.set("report_frontend", () => null);
  for (const path of ["approvals", "modules", "schedules", "goals"]) {
    desktop.http.set("GET /api/v1/" + path, () => ({ json: [] }));
  }
});

test("room mentions and participant removals stay in sync", async ({ desktop, page }) => {
  await desktop.open();
  const draft = page.locator("textarea:visible").first();
  await draft.fill("@");
  const list = page.getByRole("listbox");
  await expect(list).toContainText("Observer");
  await expect(list).not.toContainText("Another");
  await list.getByText("@observer", { exact: true }).click();
  const chips = page.locator('[aria-label="Recipients"]');
  await expect(chips).toContainText("Observer");
  await draft.fill("hello");
  await expect(chips).toHaveCount(0);
  await page.locator('[data-overview-pin-toggle][aria-pressed=false]').click();
  await page.getByRole('button', {name: 'Remove @reviewer'}).click();
  await page.getByRole('alertdialog').getByRole('button', {name:'Cancel'}).click();
  await expect(page.locator('[data-overview-member=reviewer]')).toBeVisible();
  await page.locator('[data-participants-add-btn]').click();
  const rows = page.locator('[data-participant-row]');
  const order = () => rows.evaluateAll(els => els.map(el => el.getAttribute('data-participant-row')));
  const initial = await order();
  expect(initial).toHaveLength(3);
  await page.locator('[data-participant-row=another] button').first().click();
  expect(await order()).toEqual(initial);
  await page.locator('[data-participant-row=reviewer] button').first().click();
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByRole('alertdialog')).toContainText('@reviewer');
  expect(desktop.requests).not.toContain('PATCH /api/v1/rooms/room-a');
  await page.getByRole('alertdialog').getByRole('button', {name:'Remove'}).click();
  await expect(page.locator('[data-overview-member=reviewer]')).toHaveCount(0);
  await draft.fill('@');
  await expect(list).toContainText('Another');
  await expect(list).not.toContainText('Reviewer');
});

test("creates a dependent DAG in the current room", async ({ desktop, page }) => {
  let request;
  desktop.http.set('POST /api/v1/rooms/room-a/goals', (_, body) => {
    request = JSON.parse(body!);
    return { json: { ...goal, goal: { ...goal.goal, title: 'Release' } } };
  });
  await desktop.open();
  await page.locator('[data-overview-pin-toggle][aria-pressed=false]').click();
  await page.getByRole('button', { name: 'Create Goal DAG' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByLabel('Goal title').fill('Release');
  await expect(dialog.getByLabel('Workspace')).toHaveValue('C:/Users/cc/Desktop/flock');
  await dialog.getByLabel('Task 1', { exact: true }).fill('Plan');
  await dialog.getByRole('button', { name: 'Add task' }).click();
  await dialog.getByLabel('Task 2', { exact: true }).fill('Review');
  await dialog.getByLabel('Assignee 2').selectOption('reviewer');
  await dialog.getByRole('checkbox', { name: /Plan/ }).check();
  await dialog.getByRole('button', { name: 'Add task' }).click();
  await dialog.getByRole('button', { name: 'Remove task 3' }).click();
  await dialog.getByRole('button', { name: 'Create Goal DAG' }).click();
  await expect(dialog).toHaveCount(0);
  expect(request).toMatchObject({ title: 'Release', tasks: [
    { key:'task-1', instruction:'Plan', assignee_peer:'observer' },
    { key:'task-2', instruction:'Review', assignee_peer:'reviewer', blocked_by:['task-1'] },
  ] });
  await expect(page.locator('[data-room-overview]')).toContainText('Release');
});

for (const theme of ['light', 'dark'] as const) {
  test('opaque model menu and transient copy feedback in ' + theme, async ({ desktop, page }) => {
    await page.addInitScript(() => Object.defineProperty(navigator, 'clipboard', { value: { writeText: async () => {} } }));
    await desktop.open({preferences: {theme}});
    const edge = page.locator('[data-edge-key] path').first();
    // A straight horizontal SVG path has zero bounding-box height even with a visible stroke.
    await expect(edge).toBeAttached();
    expect(await edge.evaluate(el => (el as SVGPathElement).getTotalLength())).toBeGreaterThan(0);
    expect(Number(await edge.getAttribute('opacity'))).toBeGreaterThanOrEqual(0.65);
    expect(Number(await edge.getAttribute('stroke-width'))).toBeGreaterThanOrEqual(1.8);
    await page.getByRole('button', { name:'Session', exact:true }).click();
    const popover = page.locator('[data-slot=popover-content]');
    await expect(popover).toBeVisible();
    await expect(popover).not.toHaveCSS('background-color', 'rgba(0, 0, 0, 0)');
    await page.keyboard.press('Escape');
    await page.locator('[data-overview-pin-toggle][aria-pressed=false]').click();
    const copy = page.getByTitle('Copy room ID');
    const before = await copy.boundingBox();
    await copy.click();
    const toast = page.locator('[data-sonner-toast]').filter({hasText:'Copied'});
    await expect(toast).toBeVisible();
    await expect(page.locator('[data-room-overview]')).not.toContainText('Copied');
    expect((await copy.boundingBox())?.y).toBe(before?.y);
    await expect(toast).toHaveCount(0);
    await page.locator('[data-participants-add-btn]').click();
    await page.getByLabel('Change model for @observer').last().click();
    const menu = page.locator('[data-slot=select-content]');
    await expect(menu).toBeVisible();
    await expect(menu).not.toHaveCSS('background-color', 'rgba(0, 0, 0, 0)');
  });
}

test('worktree access denied keeps the form and accepts a different destination', async ({ desktop, page }) => {
  await page.addInitScript(() => Object.defineProperty(navigator, 'platform', {value:'Win32'}));
  desktop.http.set('GET /api/v1/modules', () => ({ json: [{
    id:'worktree', descriptor:{id:'worktree', display_name:'Git Worktree', description:'Worktrees',
      npm_package:'@flock-hub/worktree', binary_name:'flock-worktree', cli_aliases:[], standalone_capable:true,
      dependencies:[], mcp_tools:[]}, installed:true, enabled:true, running:true, installing:false, update_available:false,
  }] }));
  desktop.http.set('GET /api/v1/peers/observer/workspaces', () => ({json:{ workspaces:[] }}));
  const requests: unknown[] = [];
  desktop.http.set('POST /api/v1/rooms', (_, body) => {
    requests.push(JSON.parse(body!).create_worktree);
    return { status:500, json:{error:'internal error: filesystem error: 拒绝访问。 (os error 5)'} };
  });
  await desktop.open();
  await page.getByRole('button', { name:'New chat', exact:true }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByText('@observer', {exact:true}).click();
  await dialog.getByLabel('Workspace', {exact:true}).fill('C:/Users/cc/Desktop/flock');
  await dialog.getByText('Create isolated Worktree').click();
  await dialog.getByLabel('Worktree name').fill('test-pr');
  await dialog.getByRole('button', {name:'Create room'}).click();
  await expect(dialog.getByRole('alert')).toContainText('writable');
  await page.setViewportSize({width: 830, height: 580});
  await dialog.getByLabel('Worktree destination').fill('C:/dev/test-pr');
  await dialog.getByRole('button', {name:'Create room'}).click();
  await expect.poll(() => requests.length).toBe(2);
  expect(requests[1]).toMatchObject({name:'test-pr', repo_root:'C:/Users/cc/Desktop/flock', path:'C:/dev/test-pr', no_artifacts:true});
});

test('narrow update card and missing module navigation', async ({ desktop, page }) => {
  desktop.http.set('GET /api/v1/worktrees', () => ({status:503, json:{error:'module_required',module:'worktree'}}));
  await page.setViewportSize({ width: 830, height: 640 });
  await desktop.open();
  await page.keyboard.press('Control+,');
  const settings = page.getByRole('dialog');
  const card = settings.locator('section[aria-labelledby=settings-update-title]');
  await card.scrollIntoViewIfNeeded();
  expect(await card.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
  await expect(card.locator('[class*=versionRow]')).toHaveCSS('column-gap', '16px');
  await expect(card.locator('button').first()).toHaveCSS('white-space', 'nowrap');
  await settings.getByRole('button', { name:'Projects', exact:true }).click();
  await settings.getByRole('button', { name:'Install module' }).click();
  await expect(settings.getByRole('button', { name:'Install module' })).toHaveCount(0);
});
