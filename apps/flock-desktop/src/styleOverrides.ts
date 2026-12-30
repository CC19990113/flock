import { light, motion, previewLight, variables } from "./styles/defaults.json";

export const STYLE_STORAGE_KEY = "flock.desktop.styleOverrides.v1";

export class StyleError extends Error {
  constructor(
    readonly kind: "json" | "version" | "field" | "object" | "selector" | "property" | "value" | "resource" | "storage",
    readonly path = "",
  ) {
    super(kind);
  }
}

function record(value: unknown, path: string): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    throw new StyleError("object", path);
  }
  return value as Record<string, unknown>;
}

function parse(raw: string) {
  let data: unknown;
  try {
    data = JSON.parse(raw);
  } catch {
    throw new StyleError("json");
  }
  const config = record(data, "$");
  if (config.version !== 1) throw new StyleError("version", "version");
  for (const key of Object.keys(config)) {
    if (!["version", "variables", "light", "dark", "rules"].includes(key)) {
      throw new StyleError("field", key);
    }
  }
  return config;
}

// CSS custom properties are untyped. Validate the built-in ones against their
// consumers while still accepting new names, for example --my-spacing.
function grammar(name: string): string {
  if (!name.startsWith("--")) return name;
  if (![variables, motion, light, previewLight].some(group => Object.hasOwn(group, name))) return name;
  if (/^--font-(sans|mono)$/.test(name)) return "font-family";
  if (/^--(font-size-base|text-(xs|sm|base|md|lg))$/.test(name)) return "font-size";
  if (name.startsWith("--line-height-")) return "line-height";
  if (name.startsWith("--duration-")) return "transition-duration";
  if (name.startsWith("--z-")) return "z-index";
  if (/^--(ease-|m3-spring-)/.test(name)) return "transition-timing-function";
  if (name === "--focus-ring") return "outline";
  if (/^--(radius|field-radius)/.test(name)) return "border-radius";
  if (/^--(space-|control-|titlebar-|sidebar-.*width|macos-|focus-(width|offset)|field-border-width)/.test(name)) return "width";
  if (name === "--glass-blur") return "filter";
  if (name.startsWith("--shadow-") || name.endsWith("-shadow")) return "box-shadow";
  return "color";
}

function declarations(input: unknown, path: string, variables: boolean) {
  const entries: Record<string, string> = Object.create(null);
  for (const [name, value] of Object.entries(record(input, path))) {
    const field = path + "." + name;
    if (variables ? !/^--[\w-]+$/.test(name) : !/^-?[a-z][a-z0-9-]*$/.test(name)) {
      throw new StyleError("property", field);
    }
    if (typeof value !== "string" || !value.trim()) throw new StyleError("value", field);
    // No escapes or comments to disguise resource functions. image-set and
    // image can load strings directly, including inside a variable or fallback.
    if (/\\|\/\*|(?:url|src|image|image-set|cross-fade|paint)\s*\(/i.test(value)) {
      throw new StyleError("resource", field);
    }
    if (/[;{}!@\x00-\x1f]/.test(value) || !CSS.supports(grammar(name), value)) {
      throw new StyleError("value", field);
    }
    entries[name] = value;
  }
  return entries;
}

function addRule(sheet: CSSStyleSheet, selector: string, values: Record<string, string>) {
  let rule: CSSStyleRule;
  try {
    if (!selector.trim() || /[{};@\\\x00-\x1f]|\/\*/.test(selector)) throw new Error();
    const index = sheet.insertRule(selector + " {}", sheet.cssRules.length);
    rule = sheet.cssRules[index] as CSSStyleRule;
  } catch {
    throw new StyleError("selector", "rules." + selector);
  }
  // Author-important declarations beat the normal inline font preferences
  // and component styles. Removing this sheet reveals the latest preferences.
  for (const [name, value] of Object.entries(values)) {
    rule.style.setProperty(name, value, "important");
  }
}

function prepare(raw: string) {
  const { variables = {}, light = {}, dark = {}, rules = {} } = parse(raw);
  const shared = declarations(variables, "variables", true);
  const next = document.createElement("style");
  next.media = "not all";
  document.head.append(next);
  try {
    const sheet = next.sheet!;
    for (const [theme, input] of Object.entries({ light, dark })) {
      const selector = `:root[data-theme="${theme}"], [data-ui-style][data-theme="${theme}"]`;
      const values = { ...shared, ...declarations(input, theme, true) };
      addRule(sheet, selector, values);

      // Keep the original thumbnail artwork until a matching color is customized.
      const colors: Record<string, string> = {};
      for (const [part, keys] of Object.entries({
        canvas: ["--bg-canvas", "--background"],
        sidebar: ["--bg-sidebar", "--sidebar"],
        card: ["--bg-surface", "--card"],
        accent: ["--accent-primary", "--primary", "--accent"],
      })) {
        const key = keys.find(key => Object.hasOwn(values, key));
        if (key) colors["--preview-" + part] = `var(${key})`;
      }
      if (Object.keys(colors).length) addRule(sheet, `[data-style-preview][data-theme="${theme}"]`, colors);
    }
    for (const [selector, input] of Object.entries(record(rules, "rules"))) {
      addRule(sheet, selector, declarations(input, "rules." + selector, false));
    }
    return next;
  } catch (error) {
    next.remove();
    throw error;
  }
}

let savedSheet: HTMLStyleElement | undefined;
let previewSheet: HTMLStyleElement | undefined;
let state = { saved: null as string | null, paused: false, preview: false, error: null as StyleError | null };
const listeners = new Set<() => void>();

export const getStyleState = () => state;
export function subscribeStyles(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

function update(next: typeof state) {
  state = next;
  previewSheet?.remove();
  previewSheet = undefined;
  if (savedSheet) savedSheet.media = state.paused ? "not all" : "all";
  listeners.forEach(listener => listener());
}

export function initializeStyles() {
  let saved: string | null = null;
  try {
    saved = window.localStorage.getItem(STYLE_STORAGE_KEY);
    if (saved !== null) savedSheet = prepare(saved);
    update({ saved, paused: false, preview: false, error: null });
  } catch (error) {
    // Keep malformed input editable. Never let it prevent the app from mounting.
    update({ saved, paused: false, preview: false, error: error instanceof StyleError ? error : new StyleError("storage") });
  }
}

export function previewStyles(raw: string) {
  const sheet = prepare(raw);
  previewSheet?.remove();
  previewSheet = sheet;
  if (savedSheet) savedSheet.media = "not all";
  sheet.media = "all";
  state = { ...state, preview: true };
  listeners.forEach(listener => listener());
}

export function cancelStylePreview() {
  if (previewSheet) update({ ...state, preview: false });
}

export function pauseStyles() {
  if (savedSheet || previewSheet) update({ ...state, preview: false, paused: Boolean(savedSheet) });
}

export function saveStyles(raw: string | null) {
  const next = raw === null ? undefined : prepare(raw);
  try {
    if (raw === null) window.localStorage.removeItem(STYLE_STORAGE_KEY);
    else window.localStorage.setItem(STYLE_STORAGE_KEY, raw);
  } catch {
    next?.remove();
    throw new StyleError("storage");
  }
  savedSheet?.remove();
  savedSheet = next;
  update({ saved: raw, paused: false, preview: false, error: null });
}
