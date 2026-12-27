import { existsSync } from "node:fs";
import { defineConfig } from "@playwright/test";

const chrome = process.platform === "win32" &&
  existsSync("C:/Program Files/Google/Chrome/Application/chrome.exe");

// R2/R3 still check for a literal "1" when Playwright collects their specs.
// Resolve the default only in this test process, after Vite has built the app.
const roomsPage = (process.env.VITE_FLOCK_UI_SHELL ?? "1") === "1" &&
  (process.env.VITE_FLOCK_UI_ROOMS ?? "1") === "1";
if (roomsPage) process.env.VITE_FLOCK_UI_ROOMS ??= "1";

export default defineConfig({
  testDir: "./e2e",
  forbidOnly: true,
  workers: 3,
  retries: 0,
  timeout: 60_000,
  expect: { timeout: 4_000 },
  reporter: "list",
  use: {
    browserName: "chromium",
    channel: process.env.FLOCK_UI_CHANNEL || (chrome ? "chrome" : undefined),
    serviceWorkers: "block",
    viewport: { width: 900, height: 620 },
    deviceScaleFactor: 1,
    locale: "en-US",
    timezoneId: "UTC",
    reducedMotion: "reduce",
    actionTimeout: 5_000,
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
  projects: [
    {
      name: "e2e",
      testIgnore: [
        "**/*.matrix.spec.ts",
        ...(roomsPage ? [] : ["**/03/R2/**", "**/03/R3/**"]),
      ],
      outputDir: "qa/ui/output/e2e",
    },
    {
      name: "matrix",
      testMatch: "**/*.matrix.spec.ts",
      outputDir: "qa/ui/output/matrix",
    },
  ],
});
