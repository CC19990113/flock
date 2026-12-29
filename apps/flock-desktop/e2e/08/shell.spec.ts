import { getMessages } from "../../src/i18n";
import { goal, harness, message, room } from "../../tests/ui/shared/data";
import { tabs } from "../../tests/ui/shared/scenarios";
import { test, expect } from "../shared/desktop";
import { settle, visit } from "../shared/navigation";

const t = getMessages("en");

test("08c shell selects exactly one frame, with ten ordered destinations and one active badge", async ({ desktop, page }) => {
  await desktop.open();
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  const aside = page.locator("aside").filter({ has: page.locator('[aria-controls="desktop-content"]') });
  await expect(aside).toHaveCount(1);
  await expect(page.locator("#desktop-content")).toHaveCount(1);
  const rail = await aside.getAttribute("data-rail");
  const workspace = rail !== null;
  const flag = process.env.VITE_FLOCK_UI_SHELL;
  test.info().annotations.push({
    type: "shell",
    description: workspace ? `workspace (aside data-rail=${rail})` : "legacy (no aside data-rail)",
  });
  expect(workspace, "check the selected build and VITE_FLOCK_UI_SHELL").toBe(flag === undefined || flag === "1");
  await expect(page.locator(".app-shell")).toHaveCount(workspace ? 0 : 1);
  const buttons = aside.locator('[aria-controls="desktop-content"]');
  await expect(buttons).toHaveCount(tabs.length);
  for (const [index, tab] of tabs.entries()) {
    const label = (await buttons.nth(index).getAttribute("aria-label"))?.split(" · ")[0];
    expect(label).toBe(t.app.tabs[tab].nav);
  }
  await expect(buttons.nth(tabs.indexOf("roster"))).toHaveAccessibleName(t.app.tabs.roster.nav + " · 1");
  await expect(aside.locator('[aria-current="page"]')).toHaveCount(1);
  await expect(buttons.first()).toHaveAttribute("aria-current", "page");
  if (workspace) {
    await expect(page.locator("header[data-tauri-drag-region]")).toHaveCSS("height", "48px");
    await expect(aside.getByRole("group")).toHaveCount(4);
    await expect(aside).toHaveCSS("width", "56px");
    await expect(page.locator(".topbar-nav")).toHaveCount(0);
    await page.setViewportSize({ width: 1040, height: 780 });
    await expect(aside).toHaveAttribute("data-rail", "true");
    await page.keyboard.press("Control+b");
    await expect(aside).toHaveCSS("width", "208px");
    await page.setViewportSize({ width: 1041, height: 780 });
    await expect(aside).toHaveAttribute("data-rail", "false");
  } else {
    await expect(aside).toHaveClass(/\bsidebar\b/);
  }
  await page.setViewportSize({ width: 1180, height: 780 });
  const toggle = page.locator("header button[aria-expanded]").first();
  await expect(toggle).toHaveAttribute("aria-expanded", "true");
  await page.keyboard.press("Meta+b");
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  if (workspace) {
    await expect(aside).toHaveCSS("width", "56px");
    await page.setViewportSize({ width: 900, height: 620 });
    await page.keyboard.press("Control+b");
    await expect(aside).toHaveCSS("width", "208px");
    await page.setViewportSize({ width: 1180, height: 780 });
    await expect(aside).toHaveCSS("width", "56px");
  } else {
    await expect(page.locator(".topbar-nav button")).toHaveCount(10);
  }
  await page.keyboard.press("Control+b");
  await expect(toggle).toHaveAttribute("aria-expanded", "true");
  await expect.poll(() => page.evaluate(() => localStorage.getItem("flock.desktop.sidebarCollapsed.v1"))).toBe("0");
  expect(desktop.socketOpens).toBe(1);
});

test("08c shell ignores shortcuts during editing and dialogs and restores keyboard focus", async ({ desktop, page }) => {
  await desktop.open();
  const toggle = page.locator("header button[aria-expanded]").first();
  const before = await toggle.getAttribute("aria-expanded");
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  if (await page.locator("[data-rooms-bento]").isVisible()) {
    await page.getByRole("button", { name: t.rooms.toggleMessageSearch, exact: true }).click();
  }
  const search = page.getByPlaceholder(t.rooms.searchPlaceholder);
  await search.press("Control+b");
  await settle(page);
  expect(await toggle.getAttribute("aria-expanded")).toBe(before);
  const queue = page.locator(".metric-pill-btn");
  await queue.click();
  await expect(page.getByRole("dialog")).toBeVisible();
  await page.keyboard.press("Meta+b");
  await settle(page);
  expect(await toggle.getAttribute("aria-expanded")).toBe(before);
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(queue).toBeFocused();
  await page.keyboard.press("Control+b");
  await expect(toggle).toHaveAttribute("aria-expanded", String(before !== "true"));
});

test("08c shell routes a goal notification to the requested goal and its room, then preserves selection", async ({ desktop, page }) => {
  const target = { ...goal.goal, id: "goal-b", room_id: "room-b", title: "Inspect second room" };
  desktop.http.set("GET /api/v1/goals", () => ({ json: [goal, { ...goal, goal: target }] }));
  desktop.http.set("GET /api/v1/rooms", () => ({ json: [room, { ...room, id: target.room_id, title: "Second room" }] }));
  desktop.http.set("GET /api/v1/rooms/room-b/messages", () => ({ json: [
    { ...message, id: "message-b", room_id: target.room_id, content: "Room B only" },
  ] }));
  await desktop.open({ web: "unlocked" });
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  await visit(page, "goals");
  await expect(page.getByRole("heading", { name: goal.goal.title })).toBeVisible();
  await visit(page, "rooms");
  desktop.send({ type: "goal_attention", payload: {
    goal_id: target.id, goal_title: target.title, room_id: target.room_id,
    kind: "needs_input", message: "Needs input: synthetic question",
  } });
  const toast = page.locator("[data-sonner-toast]").filter({ hasText: target.title });
  await toast.getByRole("button", { name: t.goals.toastAction }).click();
  await expect(page.getByRole("heading", { name: target.title })).toBeVisible();
  await page.getByRole("button", { name: t.goals.openRoomBtn, exact: true }).click();
  await expect(page.getByText("Room B only", { exact: true })).toBeVisible();
  await expect(page.getByText(message.content, { exact: true })).toHaveCount(0);
  await visit(page, "goals");
  await expect(page.getByRole("heading", { name: target.title })).toBeVisible();
  expect(desktop.socketOpens).toBe(1);
});

test("08c shell restores the harnesses scroll position after a round trip to rooms", async ({ desktop, page }) => {
  const ids = ["chatgpt", "claude", "antigravity", "grok", "qoder", "kimi", "zcode", "codebuddy_cn"];
  desktop.http.set("GET /api/v1/harnesses", () => ({ json: ids.map(id => ({ ...harness, id, name: id })) }));
  await desktop.open();
  await visit(page, "harnesses");
  const scroll = page.locator("main .page-scroll");
  await scroll.hover();
  await page.mouse.wheel(0, 180);
  await expect.poll(() => scroll.evaluate(el => el.scrollTop)).toBeGreaterThan(0);
  await settle(page);
  const top = await scroll.evaluate(el => el.scrollTop);
  await visit(page, "rooms");
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  await visit(page, "harnesses");
  await expect(scroll).toHaveJSProperty("scrollTop", top);
});

test("08c shell consumes off-page deltas once and routes one pairing toast", async ({ desktop, page }) => {
  await desktop.open();
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  await visit(page, "settings");
  const delta = { room_id: room.id, peer_id: "observer", session_id: "session-a", kind: "text" as const };
  const chunks = Array.from({ length: 32 }, (_, i) => "part" + i + ".");
  for (const chunk of chunks) desktop.send({ type: "stream_delta", payload: { ...delta, delta: chunk } });
  desktop.send({ type: "federation_pair_requested", payload: {
    request_id: "pair-a", from_name: "Synthetic device", from_os: "test", from_node_id: "node-b",
    from_url: "http://flock.test", from_ip: "127.0.0.1", verification_code: "000000",
    status: "pending", created_at: room.created_at, expires_at: room.created_at + 600,
  } });
  const toast = page.locator("[data-sonner-toast]").filter({ hasText: "Synthetic device" });
  await expect(toast).toHaveCount(1);
  await toast.getByRole("button", { name: t.federation.viewFederationBtn }).click();
  await expect(page.locator(".topbar-title")).toHaveText(t.app.tabs.federation.title);
  await visit(page, "rooms");
  await expect(page.getByText(chunks.join(""), { exact: true })).toBeVisible();
  expect(desktop.socketOpens).toBe(1);
  expect(desktop.sockets.size).toBe(1);
});

test("08c shell retains data on malformed lists and clears the stale warning after a valid retry", async ({ desktop, page }) => {
  await desktop.open();
  const saved = page.getByText(message.content, { exact: true });
  await expect(saved).toBeVisible();
  desktop.http.set("GET /api/v1/rooms", () => ({ json: { rooms: [{ id: "invalid" }] } }));
  await page.locator(".metric-pill-btn").click();
  await page.getByRole("button", { name: t.app.queueRefresh, exact: true }).click();
  const stale = page.getByRole("status").filter({ hasText: /out of date.*Rooms/i });
  await expect(stale).toBeVisible();
  await expect(saved).toBeVisible();
  await page.keyboard.press("Escape");
  desktop.http.delete("GET /api/v1/rooms");
  await stale.getByRole("button", { name: t.app.retry }).click();
  await expect(stale).toHaveCount(0);
  await expect(saved).toBeVisible();
  expect(desktop.socketOpens).toBe(1);
});

test("08c shell starts the locked web entry without a socket and opens one on unlock", async ({ desktop, page }) => {
  await desktop.open({ web: "locked" });
  const field = page.locator('input[type="password"]');
  await expect(field).toBeVisible();
  expect(desktop.socketOpens).toBe(0);
  await field.fill("fixture");
  await page.getByRole("button", { name: t.app.webUnlockBtn }).click();
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  await expect.poll(() => desktop.socketOpens).toBe(1);
  expect(desktop.commands).toEqual([]);
});
