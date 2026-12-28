import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    include: [
      "src/features/settings/model/update.test.ts",
      "src/features/harnesses/{doctor,changes,operations}.test.ts",
      "src/features/onboarding/model.test.ts",
    ],
    environment: "node",
    setupFiles: ["./tests/ui/shared/isolate.ts"],
    restoreMocks: true,
    unstubGlobals: true,
  },
});
