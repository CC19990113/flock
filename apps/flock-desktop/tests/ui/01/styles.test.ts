import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { preprocessCSS, resolveConfig } from "vite";
import { expect, test } from "vitest";

test("Vite keeps the legacy page styles below the focus and component layer", async () => {
  const file = resolve("src/styles.css");
  const config = await resolveConfig({ configFile: false }, "build");
  const { code } = await preprocessCSS(readFileSync(file, "utf8"), file, config);
  const layers = ["tokens", "themes", "base", "legacy", "primitives"];
  expect(code).toContain("@layer " + layers.join(", ") + ";");
  // legacy.css and memory.css contribute consecutive blocks to the same layer.
  const blocks = [...code.matchAll(/@layer (\w+)\s*\{/g)].map(match => match[1]);
  expect(blocks.filter((layer, i) => layer !== blocks[i - 1])).toEqual(layers);
  expect(code).toContain(".gm-workbench");
  expect(code).not.toContain("@import");
  expect(code).toMatch(/--accent-primary:\s*var\(--accent\)/);
  expect(code).toMatch(/--bg-subtle:\s*[^;]+;/);
  expect(code).toMatch(/:focus-visible[^{}]*\{[^}]*outline:\s*var\(--focus-ring\)/);
});
