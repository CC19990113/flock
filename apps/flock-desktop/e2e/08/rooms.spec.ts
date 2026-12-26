import { getMessages } from "../../src/i18n";
import { message, room } from "../../tests/ui/shared/data";
import { expect, test } from "../shared/desktop";
import { visit } from "../shared/navigation";

test("08c rooms isolates off-page streams and keeps ambiguous replies intact through replay", async ({ desktop, page }) => {
  const other = { ...room, id: "room-b", title: "Second room" };
  const history = [message];
  const otherHistory = [{ ...message, room_id: other.id, content: "B history" }];
  desktop.http.set("GET /api/v1/rooms", () => ({ json: [room, other] }));
  desktop.http.set("GET /api/v1/rooms/room-a/messages", () => ({ json: history }));
  desktop.http.set("GET /api/v1/rooms/room-b/messages", () => ({ json: otherHistory }));
  await desktop.open();
  const main = page.getByRole("main");
  const text = (value: string) => main.getByText(value, { exact: true });
  await expect(text(message.content)).toBeVisible();
  await expect(main.locator('textarea, [contenteditable="true"]')).toHaveCount(0);
  const workspace = (await main.locator("[data-rooms-page]").count()) === 1;
  test.info().annotations.push({ type: "rooms", description: workspace ? "RoomsPage" : "RoomsView" });
  await expect(main.locator("[data-rooms-page], .split-view")).toHaveCount(1);
  const shell = process.env.VITE_FLOCK_UI_SHELL ?? "1";
  const rooms = process.env.VITE_FLOCK_UI_ROOMS ?? "1";
  expect(workspace).toBe(shell === "1" && rooms === "1");
  await visit(page, "settings");
  const stream = { peer_id: message.from_peer, session_id: "shared", message_id: "q1" };
  desktop.send({ type: "stream_delta", payload: { ...stream, delta: "missing room" } });
  for (const part of ["one", "two", "three"]) {
    desktop.send({ type: "stream_delta", payload: { ...stream, room_id: room.id, delta: "A-" + part } });
    desktop.send({ type: "stream_delta", payload: { ...stream, room_id: other.id, delta: "B-" + part } });
  }
  desktop.send({ type: "stream_delta", payload: {
    ...stream, room_id: room.id, message_id: "q2", delta: "parallel",
  } });
  await visit(page, "rooms");
  const a = "A-oneA-twoA-three";
  const b = "B-oneB-twoB-three";
  await expect(text(a)).toBeVisible();
  await expect(text("parallel")).toBeVisible();
  await expect(main).not.toContainText("missing room");
  await expect(main).not.toContainText("B-one");

  // Replaying this message after q1 completes must not bind it to the now unique q2.
  const ambiguous = {
    ...message, id: "unspecified", content: "unattributed", from_session: stream.session_id,
    created_at: await page.evaluate(() => Date.now()),
  };
  history.push(ambiguous);
  desktop.send({ type: "message_created", payload: ambiguous });
  await expect(text(ambiguous.content)).toHaveCount(1);
  await expect(text(a)).toHaveCount(1);
  await expect(text("parallel")).toHaveCount(1);
  const final = { ...ambiguous, id: "matched", reply_to: stream.message_id, content: "A complete" };
  history.push(final);
  desktop.send({ type: "message_created", payload: final });
  desktop.send({ type: "message_created", payload: ambiguous });
  desktop.send({ type: "message_created", payload: final });
  desktop.send({ type: "stream_delta", payload: { ...stream, room_id: room.id, delta: "late fragment" } });
  await expect(text(final.content)).toHaveCount(1);
  await expect(text(a)).toHaveCount(0);
  await expect(text("parallel")).toHaveCount(1);
  await expect(main).not.toContainText("late fragment");

  await main.getByRole("button").filter({ hasText: other.title }).click();
  await expect(text("B history")).toBeVisible();
  await expect(text(b)).toBeVisible();
  await expect(main).not.toContainText(/missing room|A complete|parallel|unattributed/);
  await main.getByRole("button").filter({ hasText: room.title }).click();
  await expect(text(final.content)).toHaveCount(1);
  await expect(text(ambiguous.content)).toHaveCount(1);
  await expect(text("parallel")).toHaveCount(1);
  await expect(main).not.toContainText(/B-one|B history|late fragment/);
  expect(desktop.requests.filter(key => !key.startsWith("GET "))).toEqual([]);
  expect(desktop.socketOpens).toBe(1);
  expect(desktop.peakSockets).toBe(1);
});

test("08c rooms expires idle fragments only after a successful history read", async ({ desktop, page }) => {
  const labels = getMessages("en").app;
  const start = Date.UTC(2026, 0, 1);
  const hour = 3_600_000;
  await page.clock.setFixedTime(start);
  await desktop.open();
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  const stream = { room_id: room.id, peer_id: message.from_peer, session_id: "shared" };
  desktop.send({ type: "stream_delta", payload: { ...stream, message_id: "old", delta: "idle reply" } });
  desktop.send({ type: "stream_delta", payload: { ...stream, message_id: "active", delta: "ongoing" } });
  const old = page.getByText("idle reply", { exact: true });
  await expect(old).toBeVisible();
  await expect(page.getByText("ongoing", { exact: true })).toBeVisible();
  await page.clock.setFixedTime(start + 23 * hour);
  desktop.send({ type: "stream_delta", payload: { ...stream, message_id: "active", delta: " reply" } });
  const active = page.getByText("ongoing reply", { exact: true });
  await expect(active).toBeVisible();

  const history = "GET /api/v1/rooms/room-a/messages";
  desktop.http.set(history, () => ({ status: 500, json: { error: "history unavailable" } }));
  await page.clock.setFixedTime(start + 25 * hour);
  await page.locator(".metric-pill-btn").click();
  await page.getByRole("button", { name: labels.queueRefresh, exact: true }).click();
  const stale = page.getByRole("status").filter({ hasText: /out of date.*Messages/i });
  await expect(stale).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(old).toBeVisible();
  await expect(active).toBeVisible();
  desktop.http.delete(history);
  await stale.getByRole("button", { name: labels.retry }).click();
  await expect(stale).toHaveCount(0);
  await expect(old).toHaveCount(0);
  await expect(active).toBeVisible();
  expect(desktop.socketOpens).toBe(1);
});
