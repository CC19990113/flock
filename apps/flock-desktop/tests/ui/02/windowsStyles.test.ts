import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect, it, vi } from "vitest";
import { desktopStyles } from "../../../styleDefaults";

it("expands theme variables for native and Vite-normalized Windows paths", () => {
  const entry = resolve("src/styles.css");
  const transform = desktopStyles().transform as Function;
  const source = readFileSync(entry, "utf8");
  for (const separator of ["/", String.fromCharCode(92)]) {
    const id = entry.split(String.fromCharCode(92)).join("/").replaceAll("/", separator);
    const css = transform.call({ addWatchFile: vi.fn() }, source, id + "?direct");
    expect(css).toContain("--space-16: 16px");
    expect(css).toContain("--popover: #ffffff");
    expect(css).not.toContain("@flock-defaults");
  }
});
