import { isTauriEnv } from "./api";
import { variables } from "./styles/defaults.json";

export type ThemeMode = "system" | "light" | "dark";
export type ThemeTransitionOrigin = { x: number; y: number };
export type ResolvedTheme = "light" | "dark";
export type UiStyleId = "instrument" | "graphite" | "ledger";
export type Density = "compact" | "comfortable";
export type MotionMode = "system" | "reduce";

export type FontFamilyId = "system" | "humanist" | "serif" | "mono";
export type MonoFamilyId = "sf_mono" | "jetbrains" | "fira" | "menlo";
export type FontSizeId = "sm" | "md" | "lg" | "xl";

export type LocaleMode = "system" | "zh-CN" | "en";
export type ResolvedLocale = "zh-CN" | "en";

export interface AppPreferences {
  uiStyle: UiStyleId;
  theme: ThemeMode;
  density: Density;
  motion: MotionMode;
  fontFamily: FontFamilyId;
  monoFamily: MonoFamilyId;
  fontSize: FontSizeId;
  locale: LocaleMode;
}

export const PREFERENCES_STORAGE_KEY = "flock.desktop.preferences.v1";

export const DEFAULT_PREFERENCES: AppPreferences = {
  // Single unified Flock skin (legacy instrument/graphite/ledger silently converge here).
  uiStyle: "graphite",
  theme: "system",
  density: "comfortable",
  motion: "system",
  fontFamily: "system",
  monoFamily: "sf_mono",
  fontSize: "md",
  locale: "system",
};

export const FONT_FAMILY_STACKS: Record<FontFamilyId, string> = {
  system: variables["--font-sans"],
  humanist:
    '"Avenir Next", "PingFang SC", "Hiragino Sans GB", "Helvetica Neue", "Segoe UI", sans-serif',
  serif:
    '"New York", "Songti SC", "STSong", Georgia, "Times New Roman", serif',
  mono:
    '"SF Mono", ui-monospace, SFMono-Regular, Menlo, Monaco, "PingFang SC", Consolas, monospace',
};

export const MONO_FAMILY_STACKS: Record<MonoFamilyId, string> = {
  sf_mono: variables["--font-mono"],
  jetbrains:
    '"JetBrains Mono", "SF Mono", ui-monospace, Menlo, Monaco, Consolas, monospace',
  fira:
    '"Fira Code", "SF Mono", ui-monospace, Menlo, Monaco, Consolas, monospace',
  menlo: 'Menlo, Monaco, Consolas, "Courier New", monospace',
};

export const FONT_SIZE_PX: Record<FontSizeId, number> = {
  sm: 12,
  md: Number.parseFloat(variables["--font-size-base"]),
  lg: 14,
  xl: 15,
};

function isOneOf<T extends string>(val: unknown, allowed: readonly T[]): val is T {
  return typeof val === "string" && (allowed as readonly string[]).includes(val);
}

export function loadPreferences(): AppPreferences {
  if (typeof window === "undefined") {
    return { ...DEFAULT_PREFERENCES };
  }
  try {
    const raw = window.localStorage.getItem(PREFERENCES_STORAGE_KEY);
    if (!raw) return { ...DEFAULT_PREFERENCES };
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    return {
      // Silently accept legacy uiStyle values and converge to the single unified skin.
      uiStyle: isOneOf(parsed.uiStyle, [
        "instrument",
        "graphite",
        "ledger",
      ] as const)
        ? "graphite"
        : DEFAULT_PREFERENCES.uiStyle,
      theme: isOneOf(parsed.theme, ["system", "light", "dark"] as const)
        ? parsed.theme
        : DEFAULT_PREFERENCES.theme,
      density: isOneOf(parsed.density, ["compact", "comfortable"] as const)
        ? parsed.density
        : DEFAULT_PREFERENCES.density,
      motion: isOneOf(parsed.motion, ["system", "reduce"] as const)
        ? parsed.motion
        : DEFAULT_PREFERENCES.motion,
      fontFamily: isOneOf(parsed.fontFamily, [
        "system",
        "humanist",
        "serif",
        "mono",
      ] as const)
        ? parsed.fontFamily
        : DEFAULT_PREFERENCES.fontFamily,
      monoFamily: isOneOf(parsed.monoFamily, [
        "sf_mono",
        "jetbrains",
        "fira",
        "menlo",
      ] as const)
        ? parsed.monoFamily
        : DEFAULT_PREFERENCES.monoFamily,
      fontSize: isOneOf(parsed.fontSize, ["sm", "md", "lg", "xl"] as const)
        ? parsed.fontSize
        : DEFAULT_PREFERENCES.fontSize,
      locale: isOneOf(parsed.locale, ["system", "zh-CN", "en"] as const)
        ? parsed.locale
        : DEFAULT_PREFERENCES.locale,
    };
  } catch {
    return { ...DEFAULT_PREFERENCES };
  }
}

export function savePreferences(prefs: AppPreferences): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(PREFERENCES_STORAGE_KEY, JSON.stringify(prefs));
  } catch {
    // Ignore storage quota or private-mode errors
  }
}

export function getSystemTheme(): ResolvedTheme {
  if (typeof window === "undefined" || !window.matchMedia) {
    return "light";
  }
  return window.matchMedia("(prefers-color-scheme: dark)").matches
    ? "dark"
    : "light";
}

export function resolveTheme(
  mode: ThemeMode,
  systemTheme: ResolvedTheme = getSystemTheme()
): ResolvedTheme {
  return mode === "system" ? systemTheme : mode;
}

export function resolveLocale(mode: LocaleMode): ResolvedLocale {
  if (mode === "zh-CN" || mode === "en") return mode;
  if (typeof navigator !== "undefined") {
    const lang = (navigator.language || "").toLowerCase();
    if (lang.startsWith("zh")) return "zh-CN";
  }
  return "en";
}

export function applyPreferencesToDocument(
  prefs: AppPreferences,
  systemTheme: ResolvedTheme = getSystemTheme()
): { resolvedTheme: ResolvedTheme; resolvedLocale: ResolvedLocale } {
  const resolvedTheme = resolveTheme(prefs.theme, systemTheme);
  const resolvedLocale = resolveLocale(prefs.locale);

  if (typeof document !== "undefined") {
    const root = document.documentElement;
    root.dataset.uiStyle = "flock";
    root.dataset.theme = resolvedTheme;
    root.classList?.toggle?.("dark", resolvedTheme === "dark");
    root.classList?.toggle?.("light", resolvedTheme === "light");
    root.dataset.density = prefs.density;
    root.dataset.motion = prefs.motion;
    root.style.colorScheme = resolvedTheme;
    root.style.setProperty("--font-sans", FONT_FAMILY_STACKS[prefs.fontFamily]);
    root.style.setProperty("--font-mono", MONO_FAMILY_STACKS[prefs.monoFamily]);
    const size = prefs.fontSize === "md" ? variables["--font-size-base"] : `${FONT_SIZE_PX[prefs.fontSize]}px`;
    root.style.setProperty("--font-size-base", size);
    root.lang = resolvedLocale;
    document.title =
      resolvedLocale === "zh-CN"
        ? "Flock — 智能体通信控制台"
        : "Flock — Agent Communication Console";
  }

  return { resolvedTheme, resolvedLocale };
}

export async function syncNativePreferences(
  theme: ThemeMode,
  locale: ResolvedLocale
): Promise<void> {
  if (!isTauriEnv()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("sync_app_preferences", { theme, locale });
  } catch {
    // Ignore in browser dev mode or older native shell
  }
}
