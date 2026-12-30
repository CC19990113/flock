import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { build } from "vite";
import { expect, test } from "vitest";

test("Vite keeps base styles below the focus, component, and utility layers", { timeout: 30000 }, async () => {
  const result = await build({
    logLevel: "silent",
    build: { write: false, cssMinify: false, rollupOptions: { input: resolve("src/styles.css") } },
  });
  if (!("output" in result)) throw new Error("Expected a single build");
  const asset = result.output.find(item => item.type === "asset" && item.fileName.endsWith(".css"));
  if (asset?.type !== "asset") throw new Error("No CSS asset");
  const code = String(asset.source);
  expect(code).not.toContain("@flock-defaults");
  const layers = ["theme", "tokens", "themes", "base", "primitives", "components", "utilities"];
  const blocks = [...code.matchAll(/^@layer (\w+)\s*\{/gm)]
    .map(match => match[1])
    .filter(layer => layers.includes(layer));
  expect([...new Set(blocks)]).toEqual(layers);
  expect(code).not.toContain("@import");
  expect(code).toMatch(/--accent-primary:\s*var\(--primary\)/);
  expect(code).toMatch(/--bg-subtle:\s*[^;]+;/);
  expect(code).toMatch(/:focus-visible[^{}]*\{[^}]*outline:\s*var\(--focus-ring\)/);
});

test("the JSON defaults preserve the unified palettes, density and global controls", () => {
  const defaults = JSON.parse(readFileSync(resolve("src/styles/defaults.json"), "utf8"));
  expect(defaults.variables["--font-size-base"]).toBe("13px");
  expect(defaults.compact["--control-min-height"]).toBe("var(--control-height-compact)");
  expect(defaults.light["--background"]).toBe("oklch(0.9702 0 0)");
  expect(defaults.dark["--background"]).toBe("oklch(13% 0.005 285.82)");
  expect(defaults.base["html, body, #root"]["line-height"]).toBe("var(--line-height-base)");
  expect(defaults.controls[":where(:focus-visible)"].outline).toBe("var(--focus-ring)");
});
