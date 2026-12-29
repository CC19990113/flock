import { resolve } from "node:path";
import { defineConfig } from "vitest/config";

export default defineConfig({
  esbuild: { jsx: "automatic" },
  resolve: {
    alias: {
      "@": resolve(__dirname, "./src"),
    },
  },
  server: {
    // cloudKits.ts intentionally consumes the checked-in adapter schema one
    // directory above the app. Keep the allow-list inside this UI worktree.
    fs: { allow: [resolve(__dirname, "../.."), resolve(__dirname)] },
  },
  test: {
    include: ["tests/ui/**/*.{spec,test}.{ts,tsx,js,mjs}"],
    environment: "node",
    setupFiles: ["./tests/ui/shared/isolate.ts"],
    restoreMocks: true,
    unstubGlobals: true,
  },
});
