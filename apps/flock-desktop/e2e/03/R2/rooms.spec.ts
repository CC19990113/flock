import { expect, test } from "../../shared/desktop";
import { message, room } from "../../../tests/ui/shared/data";
import { expanded, recent, searchCases } from "../../../tests/ui/03/R2/cases";
import type { DeliveryRecord } from "../../../src/types";

const history = "GET /api/v1/rooms/room-a/messages";
const search = "GET /api/v1/messages/search";
const other = { ...room, id: "room-b", title: "Second room" };
const otherMessage = { ...message, id: "msg-b", room_id: other.id, content: "Room B only" };

test.describe("R2 rooms", () => {
  test.skip(process.env.VITE_FLOCK_UI_ROOMS !== "1", "Requires 02c rooms build and matching test flag");
  test.use({ viewport: { width: 900, height: 620 } });

  for (const { rank, hit, requests, index } of searchCases) {
    test("opens search hit at position " + rank + " without inventing history", async ({ desktop, page }) => {
      const limits: number[] = [];
      desktop.http.set(history, url => {
        const limit = Number(url.searchParams.get("limit") || "100");
        if (limit !== 100) limits.push(limit);
        return { json: { messages: limit === 500 ? expanded.messages : recent.messages } };
      });
      desktop.http.set(search, () => ({ json: { hits: [hit] } }));
      await desktop.open();
      const rows = page.locator("[data-room-timeline] article");
      await expect(rows).toHaveCount(100);
      const input = page.getByRole("searchbox");
      await input.fill(String(rank));
      await input.press("Enter");
      await page.getByRole("button", { name: /Show message/ }).click();
      if (index === null) {
        const dialog = page.getByRole("dialog");
        await expect(dialog).toContainText("Only the matching message is available");
        await expect(dialog.getByText(hit.message.content, { exact: true })).toBeVisible();
        await expect(rows).toHaveCount(500);
        await expect(rows.filter({ hasText: hit.message.content })).toHaveCount(0);
        await dialog.getByRole("button", { name: "Back to timeline" }).click();
        await expect(dialog).toHaveCount(0);
        await expect(page.locator("[data-room-timeline]")).toBeFocused();
      } else {
        const selected = rows.nth(index);
        await expect(selected).toHaveAttribute("data-message-id", hit.message.id);
        await expect(selected).toHaveAttribute("data-highlighted", "true");
        await expect(selected).toBeInViewport();
        await expect(selected).toBeFocused();
        await expect(page.getByRole("dialog")).toHaveCount(0);
      }
      expect(limits).toEqual(requests);
      expect(desktop.socketOpens).toBe(1);
    });
  }

  test("keeps last history on expansion error, retries, and cancels a late search across rooms", async ({ desktop, page }) => {
    const { hit } = searchCases[1];
    let attempts = 0;
    desktop.http.set("GET /api/v1/rooms", () => ({ json: [room, other] }));
    desktop.http.set("GET /api/v1/rooms/room-b/messages", () => ({ json: [otherMessage] }));
    desktop.http.set(history, url => {
      if (!url.searchParams.has("limit")) return { json: recent.messages };
      if (++attempts === 1) return { status: 500, json: { error: "history unavailable" } };
      return { json: expanded.messages };
    });
    desktop.http.set(search, () => ({ json: [hit] }));
    await desktop.open();
    await expect(page.locator("[data-room-timeline] article")).toHaveCount(100);
    const input = page.getByRole("searchbox");
    await input.fill("101");
    await input.press("Enter");
    await page.getByRole("button", { name: /Show message/ }).click();
    await expect(page.getByRole("alert").filter({ hasText: "history unavailable" })).toBeVisible();
    await expect(page.locator("[data-room-timeline] article")).toHaveCount(100);
    await page.getByRole("button", { name: "Retry", exact: true }).click();
    await expect(page.locator('[data-message-id="m101"]')).toBeInViewport();
    expect(attempts).toBe(2);

    let finish!: () => void;
    const wait = new Promise<void>(resolve => { finish = resolve; });
    desktop.http.set(search, async () => { await wait; return { json: [hit] }; });
    await input.fill("another query");
    await input.press("Enter");
    await expect.poll(() => desktop.requests.filter(key => key === search).length).toBe(2);
    await page.locator('[data-room-id="room-b"]').click();
    await expect(page.getByText(otherMessage.content, { exact: true })).toBeVisible();
    const done = page.waitForResponse(response => response.url().includes("/messages/search"));
    finish();
    await done;
    await expect(page.getByRole("button", { name: /Show message/ })).toHaveCount(0);
    await expect(page.locator("[data-room-timeline] article")).toHaveCount(1);
  });

  test("restores a scrolled-up row after streaming, height changes and a room round trip", async ({ desktop, page }) => {
    desktop.http.set("GET /api/v1/rooms", () => ({ json: [room, other] }));
    desktop.http.set("GET /api/v1/rooms/room-b/messages", () => ({ json: [otherMessage] }));
    desktop.http.set(history, () => ({ json: recent.messages }));
    await desktop.open();
    const viewport = page.locator("[data-room-timeline]");
    const row = page.locator('[data-message-id="m66"]');
    await expect(row).toHaveCount(1);
    const offset = () => row.evaluate(node => node.getBoundingClientRect().top -
      node.closest("[data-room-timeline]")!.getBoundingClientRect().top);
    await row.evaluate(node => {
      const panel = node.closest("[data-room-timeline]")!;
      panel.scrollTop += node.getBoundingClientRect().top - panel.getBoundingClientRect().top + 8;
    });
    const follow = page.getByRole("button", { name: "Scroll to bottom" });
    await expect(follow).toBeVisible();
    const before = await offset();
    desktop.send({ type: "stream_delta", payload: {
      room_id: room.id, peer_id: "peer-a", session_id: "s", message_id: "q", delta: "live tail",
    } });
    await expect(page.getByText("live tail", { exact: true })).toHaveCount(1);
    await expect.poll(offset).toBeCloseTo(before, 0);
    await page.locator('[data-message-id="m80"]').evaluate(node => {
      node.querySelector("details")!.open = true;
    });
    await expect.poll(offset).toBeCloseTo(before, 0);
    await page.locator('[data-room-id="room-b"]').click();
    await expect(page.getByText(otherMessage.content, { exact: true })).toBeVisible();
    await page.locator('[data-room-id="room-a"]').click();
    await expect(row).toBeInViewport();
    await expect.poll(offset).toBeCloseTo(before, 0);
    await follow.click();
    await expect.poll(() => viewport.evaluate(el => el.scrollHeight - el.clientHeight - el.scrollTop))
      .toBeLessThanOrEqual(1);
  });

  test("keeps parallel same-session replies apart across rooms, completion replay and reconnect", async ({ desktop, page }) => {
    desktop.http.set("GET /api/v1/rooms", () => ({ json: [room, other] }));
    desktop.http.set("GET /api/v1/rooms/room-b/messages", () => ({ json: [otherMessage] }));
    await desktop.open();
    await expect(page.getByText(message.content, { exact: true })).toBeVisible();
    const first = { room_id: room.id, peer_id: message.from_peer, session_id: "same", message_id: "q1", delta: "A one" };
    desktop.send({ type: "stream_delta", payload: first });
    desktop.send({ type: "stream_delta", payload: { ...first, message_id: "q2", delta: "A two" } });
    desktop.send({ type: "stream_delta", payload: { ...first, room_id: other.id, delta: "B one" } });
    const live = page.locator('article[data-streaming="true"]');
    await expect(live).toHaveCount(2);
    const identity = await live.filter({ hasText: "A one" }).getAttribute("data-row-key");
    const final = { ...message, from_session: "same", reply_to: "q1", id: "final", content: "A done", created_at: Date.now() };
    desktop.http.set(history, () => ({ json: [message, final] }));
    desktop.send({ type: "message_created", payload: final });
    desktop.send({ type: "message_created", payload: final });
    await expect(page.locator('[data-message-id="final"]')).toHaveAttribute("data-row-key", identity!);
    await expect(live).toHaveCount(1);
    await expect(live).toContainText("A two");
    await page.locator('[data-room-id="room-b"]').click();
    await expect(live).toHaveCount(1);
    await expect(live).toContainText("B one");
    await desktop.disconnect();
    await expect.poll(() => desktop.socketOpens, { timeout: 15_000 }).toBeGreaterThan(1);
    await page.locator('[data-room-id="room-a"]').click();
    await expect(page.getByText("A done", { exact: true })).toHaveCount(1);
    await expect(page.getByText("B one", { exact: true })).toHaveCount(0);
    expect(desktop.peakSockets).toBe(1);
  });

  test("allows another failed delivery to retry while one is pending, and reports its error", async ({ desktop, page }) => {
    const first: DeliveryRecord = {
      id: "d1", message_id: message.id, room_id: room.id, from_peer: message.from_peer,
      target_peer: "first", session_strategy: { kind: "auto" }, status: "failed",
      attempts: 1, created_at: 1, updated_at: 1,
    };
    const second = { ...first, id: "d2", target_peer: "second" };
    const writes: string[] = [];
    let complete!: () => void;
    const wait = new Promise<void>(resolve => { complete = resolve; });
    desktop.http.set("GET /api/v1/deliveries", () => ({ json: [first, second] }));
    desktop.http.set("POST /api/v1/deliveries/d1/retry", async () => {
      writes.push("d1");
      await wait;
      return { json: first };
    });
    desktop.http.set("POST /api/v1/deliveries/d2/retry", () => {
      writes.push("d2");
      return writes.length === 2 ? { status: 500, json: { error: "second failed" } } : { json: second };
    });
    await desktop.open();
    const a = page.locator('[data-delivery-id="d1"] button');
    const b = page.locator('[data-delivery-id="d2"] button');
    try {
      await a.evaluate(node => { (node as HTMLButtonElement).click(); (node as HTMLButtonElement).click(); });
      await expect(a).toBeDisabled();
      await expect.poll(() => writes.length).toBe(1);
      await b.click();
      await expect(page.getByRole("alert").filter({ hasText: "second failed" })).toBeVisible();
      await expect(a).toBeDisabled();
      await b.click();
      await expect.poll(() => writes).toEqual(["d1", "d2", "d2"]);
    } finally {
      complete();
    }
    await expect(a).toBeEnabled();
  });

  test("room details preserve native resume, close on Escape and cancel deletion without writing", async ({ desktop, page }) => {
    desktop.http.set(history, () => ({ json: [{ ...message, from_session: "local-thread" }] }));
    desktop.native.set("open_in_harness", args => {
      expect(args).toMatchObject({ harnessKind: "chatgpt", sessionId: "local-thread" });
      return { mode: "terminal_session", target: "Local" };
    });
    await desktop.open();
    await page.getByRole("button", { name: "Open in App" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Local" })).toBeVisible();
    const details = page.getByRole("button", { name: "Room details" });
    await details.click();
    await page.getByRole("dialog").getByRole("button", { name: "Delete", exact: true }).click();
    await page.getByRole("alertdialog").getByRole("button", { name: "Cancel" }).click();
    await expect(page.getByRole("alertdialog")).toHaveCount(0);
    await page.keyboard.press("Escape");
    await expect(details).toBeFocused();
    expect(desktop.requests.filter(key => key.startsWith("DELETE"))).toEqual([]);
  });
});
