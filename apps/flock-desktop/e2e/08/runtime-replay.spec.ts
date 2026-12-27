import { message } from "../../tests/ui/shared/data";
import { test, expect } from "../shared/desktop";

test("a disconnected socket keeps the page mounted and exposes reconnecting status", async ({ desktop, page }) => {
  await desktop.open({ web: "unlocked" });
  await expect(page.getByRole("main")).toBeVisible();
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  await desktop.disconnect();
  await expect(page.getByRole("status")).toContainText("Connecting to flockd", { timeout: 750 });
  await expect(page.getByText(message.content, { exact: true })).toBeVisible();
  await expect.poll(() => desktop.socketOpens).toBe(2);
  await expect(page.getByRole("status").filter({ hasText: "Connecting to flockd" })).toHaveCount(0);
  desktop.send({ type: "message_created", payload: { ...message, id: "fresh", content: "After reconnect" } });
  await expect(page.getByText("After reconnect", { exact: true })).toBeVisible();
  expect(desktop.sockets.size).toBe(1);
  expect(desktop.peakSockets).toBe(1);
});

test("a 500 list response keeps the last successful room and announces stale data", async ({ desktop, page }) => {
  desktop.http.set("GET /api/v1/harnesses", () => ({ status: 500, json: { error: "synthetic harness failure" } }));
  await desktop.open();
  await expect(page.getByText("Design review", { exact: true }).first()).toBeVisible();
  desktop.http.set("GET /api/v1/rooms", () => ({ status: 500, json: { error: "synthetic" } }));
  desktop.http.delete("GET /api/v1/harnesses");
  await page.getByRole("button", { name: "Retry" }).click();
  await expect(page.getByRole("status")).toContainText("Rooms");
  await expect(page.getByText("Design review", { exact: true }).first()).toBeVisible();
});

test("the empty room result is announced as an empty state and keeps navigation semantics", async ({ desktop, page }) => {
  desktop.http.set("GET /api/v1/rooms", () => ({ status: 200, json: { rooms: [] } }));
  await desktop.open();
  await expect(page.getByRole("main")).toBeVisible();
  await expect(page.getByText("Waiting for agents to collaborate", { exact: true }).first()).toBeVisible();
  await expect(page.getByRole("navigation").first()).toBeVisible();
  await expect(page.getByRole("button", { name: "Rooms" })).toHaveAttribute("aria-current", "page");
});
