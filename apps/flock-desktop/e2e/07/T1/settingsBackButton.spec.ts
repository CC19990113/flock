import { expect, test } from "../../shared/desktop";

test.beforeEach(({ desktop }) => {
  for (const path of ["approvals", "modules", "schedules"]) {
    desktop.http.set(`GET /api/v1/${path}`, () => ({ json: [] }));
  }
  desktop.http.set("GET /api/v1/github/reminders", () => ({ json: { items: [] } }));
  desktop.http.set("GET /api/v1/peers/observer/models", () => ({ json: { models: [] } }));
  desktop.http.set("GET /api/v1/rooms/room-a/usage", () => ({
    json: { room_id: "room-a", message_count: 0, input_tokens: 0, output_tokens: 0,
      cache_read_tokens: 0, cache_write_tokens: 0, total_tokens: 0, estimated_count: 0, by_peer: {} },
  }));
  desktop.http.set("POST /api/v1/logs/frontend", () => ({ json: null }));
  desktop.native.set("report_frontend", () => null);
});

for (const { name, platform, web, minLeft, maxLeft } of [
  { name: "macOS desktop", platform: "MacIntel", minLeft: 78, maxLeft: 100 },
  { name: "Windows desktop", platform: "Win32", minLeft: 0, maxLeft: 20 },
  { name: "macOS browser", platform: "MacIntel", web: "unlocked", minLeft: 0, maxLeft: 20 },
] as const) {
  test(`settings back button clears native controls on ${name}`, async ({ desktop, page }) => {
    await page.addInitScript((value) => {
      Object.defineProperty(navigator, "platform", { value });
    }, platform);
    await desktop.open({ web });
    await page.keyboard.press("Control+,");

    const settings = page.getByRole("dialog", { name: "Settings Center" });
    const back = settings.getByRole("button", { name: "Back to rooms" });
    await expect(back).toBeVisible();
    const bounds = (await back.boundingBox())!;
    expect(bounds.y + bounds.height).toBeLessThanOrEqual(48);
    expect(bounds.x).toBeGreaterThanOrEqual(minLeft);
    expect(bounds.x).toBeLessThan(maxLeft);

    await back.click({ position: { x: 12, y: 16 } });
    await expect(settings).toHaveCount(0);
    await expect(page.locator("#desktop-content")).toBeVisible();
  });
}
