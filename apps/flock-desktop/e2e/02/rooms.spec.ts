import { getMessages } from "../../src/i18n";
import type { DeliveryRecord } from "../../src/types";
import { message, room } from "../../tests/ui/shared/data";
import { expect, test } from "../shared/desktop";
import { visit } from "../shared/navigation";

const t = getMessages("en");

test("02c rooms shares per-ID delivery locks across Queue and a remounted room", async ({ desktop, page }) => {
  const first: DeliveryRecord = {
    id: "d1", room_id: room.id, message_id: message.id, from_peer: message.from_peer,
    target_peer: "first", status: "failed", attempts: 1, session_strategy: { kind: "auto" },
    created_at: 1, updated_at: 2,
  };
  const second = { ...first, id: "d2", target_peer: "second", status: "queued" as const };
  const writes: string[] = [];
  let release!: () => void;
  const wait = new Promise<void>(resolve => { release = resolve; });
  desktop.http.set("GET /api/v1/deliveries", () => ({ json: [first, second] }));
  desktop.http.set("POST /api/v1/deliveries/d1/retry", async () => {
    writes.push("retry d1");
    await wait;
    return { json: first };
  });
  desktop.http.set("POST /api/v1/deliveries/d2/cancel", async () => {
    writes.push("cancel d2");
    await wait;
    return { json: second };
  });
  await desktop.open();
  const retry = page.getByRole("button", { name: t.rooms.retryDeliveryTitle, exact: true });
  const cancel = page.getByRole("button", { name: t.rooms.cancelDeliveryTitle, exact: true });
  try {
    await retry.click();
    await expect.poll(() => writes).toEqual(["retry d1"]);
    await visit(page, "settings");
    await page.locator(".metric-pill-btn").click();
    const queue = page.locator(".queue-popover");
    await expect(queue.getByRole("button", { name: t.app.queueRetry, exact: true })).toBeDisabled();
    const cancelInQueue = queue.getByRole("button", { name: t.app.queueCancel, exact: true });
    await cancelInQueue.evaluate((button: HTMLButtonElement) => { button.click(); button.click(); });
    await expect(cancelInQueue).toBeDisabled();
    await expect.poll(() => writes).toEqual(["retry d1", "cancel d2"]);
    await page.keyboard.press("Escape");
    await visit(page, "rooms");
    await expect(retry).toBeDisabled();
    await expect(cancel).toBeDisabled();
  } finally {
    release();
  }
  await expect(retry).toBeEnabled();
  await expect(cancel).toBeEnabled();
  expect(writes).toEqual(["retry d1", "cancel d2"]);
  expect(desktop.socketOpens).toBe(1);
});

test("02c rooms reconciles a missed final from history without dropping a parallel reply", async ({ desktop, page }) => {
  await desktop.open();
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  const shell = process.env.VITE_FLOCK_UI_SHELL;
  const rooms = process.env.VITE_FLOCK_UI_ROOMS;
  const workspace = shell === undefined || shell === "1";
  const enabled = workspace && (rooms === undefined || rooms === "1");
  await expect(page.locator("aside[data-rail]")).toHaveCount(workspace ? 1 : 0);
  await expect(page.locator("[data-rooms-page]")).toHaveCount(enabled ? 1 : 0);
  await expect(page.locator("main .split-view")).toHaveCount(enabled ? 0 : 1);
  const delta = { room_id: room.id, peer_id: message.from_peer, session_id: "same", message_id: "q1", delta: "partial one" };
  desktop.send({ type: "stream_delta", payload: delta });
  desktop.send({ type: "stream_delta", payload: { ...delta, message_id: "q2", delta: "partial two" } });
  await expect(page.getByText("partial one", { exact: true })).toBeVisible();
  const final = { ...message, id: "m1", content: "completed one", reply_to: "q1", from_session: "same", created_at: Date.now() };
  desktop.http.set("GET /api/v1/rooms/room-a/messages", () => ({ json: [message, final, final] }));
  await page.locator(".metric-pill-btn").click();
  await page.getByRole("button", { name: t.app.queueRefresh, exact: true }).click();
  await page.keyboard.press("Escape");
  await expect(page.getByText(final.content, { exact: true })).toHaveCount(1);
  await expect(page.getByText("partial one", { exact: true })).toHaveCount(0);
  await expect(page.getByText("partial two", { exact: true })).toHaveCount(1);
  expect(desktop.socketOpens).toBe(1);
});
