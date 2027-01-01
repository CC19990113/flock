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
    include: [
      "tests/ui/**/*.{spec,test}.{ts,tsx,js,mjs}",
      "src/features/modules/modules.test.ts",
      "src/features/rooms/sidebar/sidebar.test.ts",
      "src/features/rooms/composer/v2/composerV2.test.ts",
      "src/features/rooms/approvals/approvals.test.ts",
      "src/features/rooms/timeline/v2/flowGraph.test.ts",
      "src/features/rooms/timeline/v2/timelineV2.test.ts",
      "src/features/schedules/schedules.test.tsx",
      "src/components/RoomsView.schedule.test.tsx",
      "src/components/RoomsView.chat.test.tsx",
      "src/features/rooms/composer/composer.test.ts",
      "src/api.humanCoordination.test.ts",
      "src/features/rooms/HumanComposer.test.tsx",
      "src/features/rooms/RoomControlDialog.test.tsx",
    ],
    environment: "node",
    setupFiles: ["./tests/ui/shared/isolate.ts"],
    restoreMocks: true,
    unstubGlobals: true,
  },
});
