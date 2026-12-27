import { existsSync } from "node:fs";
import { defineConfig } from "@playwright/test";

const chrome = process.platform === "win32" &&
  existsSync("C:/Program Files/Google/Chrome/Application/chrome.exe");

export default defineConfig({
  testDir: "./e2e/live",
  outputDir: "qa/ui/output/live",
  forbidOnly: true,
  workers: 1,
  retries: 0,
  timeout: 60_000,
  expect: { timeout: 8_000 },
  reporter: "list",
  use: {
    browserName: "chromium",
    // CDP URL blocking alone does not prevent a WebSocket handshake.
    launchOptions: { args: ["--no-proxy-server", "--host-resolver-rules=MAP *:47200 ~NOTFOUND"] },
    channel: process.env.FLOCK_UI_CHANNEL || (chrome ? "chrome" : undefined),
    viewport: { width: 1540, height: 960 },
    locale: "en-US",
    timezoneId: "UTC",
    reducedMotion: "reduce",
    serviceWorkers: "block",
    actionTimeout: 8_000,
    // Never persist the browser session exchange or authenticated requests.
    trace: "off",
    screenshot: "off",
    video: "off",
  },
});
