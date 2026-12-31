import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import type { Plugin } from "vite";
import defaults from "./src/styles/defaults.json";

// Before startup, the system dark media query supplies a subset of dark.
const systemDark: Record<string, string> = { ...defaults.dark };
for (const key of defaults.systemDarkOmit) delete systemDark[key];
const groups: Record<string, unknown> = { ...defaults, systemDark };

function declarations(group: object): string {
  return Object.entries(group).map(([name, value]) =>
    typeof value === "string" ? `${name}: ${value};` : `${name} { ${declarations(value)} }`
  ).join("\n");
}

// Only bundled templates are expanded at build time. User JSON goes through CSSOM.
export function expandDefaults(source: string): string {
  return source.replace(/@flock-defaults (\w+);/g, (_, name) => {
    const group = groups[name];
    if (!group || typeof group !== "object" || Array.isArray(group)) {
      throw new Error(`Unknown CSS defaults group: ${name}`);
    }
    return declarations(group);
  });
}

export function desktopStyles(): Plugin {
  // Vite uses forward slashes even when node:path resolves a Windows path.
  const normalize = (path: string) => path.replaceAll("\\", "/");
  const entry = normalize(resolve(__dirname, "src/styles.css"));
  return {
    name: "flock-desktop-styles",
    enforce: "pre",
    transform(source, id) {
      if (normalize(id.split("?")[0]) !== entry) return;
      // Tailwind resolves nested imports itself. Expand our five local sheets
      // before its transform so dev and optimized builds see identical CSS.
      return source.replace(/@import "(\.\/styles\/\w+\.css)"(?: layer\((\w+)\))?;/g, (_, path, layer) => {
        const file = resolve(__dirname, "src", path);
        this.addWatchFile(file);
        const css = expandDefaults(readFileSync(file, "utf8"));
        return layer ? `@layer ${layer} {\n${css}\n}` : css;
      });
    },
  };
}
