import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { preprocessCSS, resolveConfig } from "vite";
import { expect, test } from "vitest";

test("Vite keeps base styles below the focus, component, and utility layers", async () => {
  const file = resolve("src/styles.css");
  const config = await resolveConfig({ configFile: false }, "build");
  const { code } = await preprocessCSS(readFileSync(file, "utf8"), file, config);
  const layers = ["tokens", "themes", "base", "primitives"];
  expect(code).toContain("@layer theme, tokens, themes, base, primitives, components, utilities;");
  const blocks = [...code.matchAll(/@layer (\w+)\s*\{/g)]
    .map(match => match[1])
    .filter(layer => layers.includes(layer));
  expect(blocks.filter((layer, i) => layer !== blocks[i - 1]).slice(0, 4)).toEqual(layers);
  expect(code).not.toContain("@import");
  expect(code).toMatch(/--accent-primary:\s*var\(--primary\)/);
  expect(code).toMatch(/--bg-subtle:\s*[^;]+;/);
  expect(code).toMatch(/:focus-visible[^{}]*\{[^}]*outline:\s*var\(--focus-ring\)/);
});
