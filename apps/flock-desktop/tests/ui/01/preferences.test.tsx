import { act, StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { renderToString } from "react-dom/server";
import { expect, test, vi } from "vitest";
import {
  applyPreferencesToDocument,
  DEFAULT_PREFERENCES,
  FONT_SIZE_PX,
  loadPreferences,
  PREFERENCES_STORAGE_KEY,
  savePreferences,
  syncNativePreferences,
  type FontSizeId,
} from "../../../src/preferences";
import { PreferencesProvider, usePreferences } from "../../../src/PreferencesContext";

vi.mock("../../../src/api", () => ({ isTauriEnv: () => false }));
vi.mock("../../../src/preferences", async importOriginal => ({
  ...await importOriginal<typeof import("../../../src/preferences")>(),
  syncNativePreferences: vi.fn(async () => {}),
}));

function storage(raw: string | null = null) {
  const entries = new Map([["flock.desktop.preferences.v1", raw]]);
  return {
    getItem: (key: string) => entries.get(key) ?? null,
    setItem: (key: string, value: string) => entries.set(key, value),
  };
}

test("v1 restores old fields and silently converges legacy uiStyle to the single skin", () => {
  const old = { uiStyle: "ledger", theme: "dark", locale: "zh-CN", fontSize: "lg" };
  vi.stubGlobal("window", { localStorage: storage(JSON.stringify(old)) });
  expect(loadPreferences()).toEqual({
    ...DEFAULT_PREFERENCES, ...old, uiStyle: "graphite", density: "comfortable", motion: "system",
  });

  const next = { ...loadPreferences(), density: "compact", motion: "reduce" } as const;
  savePreferences(next);
  expect(loadPreferences()).toEqual(next);
  for (const key of Object.keys(next) as (keyof typeof next)[]) {
    window.localStorage.setItem(PREFERENCES_STORAGE_KEY, JSON.stringify({ ...next, [key]: 1 }));
    expect(loadPreferences()).toEqual({ ...next, [key]: DEFAULT_PREFERENCES[key] });
  }
});

test("unreadable or unavailable storage keeps defaults usable", () => {
  for (const raw of [null, "null", "{", "[]"]) {
    vi.stubGlobal("window", { localStorage: storage(raw) });
    expect(loadPreferences()).toEqual(DEFAULT_PREFERENCES);
  }
  vi.stubGlobal("window", { get localStorage() { throw new Error("unavailable"); } });
  expect(loadPreferences()).toEqual(DEFAULT_PREFERENCES);
  expect(() => savePreferences(DEFAULT_PREFERENCES)).not.toThrow();
});

test("initializes root attributes and font size for all combinations with unified skin", () => {
  const style = { setProperty: vi.fn() };
  const root = { dataset: {}, style };
  vi.stubGlobal("document", { documentElement: root });
  for (const uiStyle of ["graphite", "instrument", "ledger"] as const) {
    for (const theme of ["light", "dark"] as const) {
      for (const fontSize of Object.keys(FONT_SIZE_PX) as FontSizeId[]) {
        applyPreferencesToDocument({ ...DEFAULT_PREFERENCES, uiStyle, fontSize }, theme);
        expect(root.dataset).toEqual({ uiStyle: "flock", theme, density: "comfortable", motion: "system" });
        expect(style.setProperty).toHaveBeenLastCalledWith("--font-size-base", FONT_SIZE_PX[fontSize] + "px");
      }
    }
  }
});

test("render alone leaves the document untouched", () => {
  const root = { dataset: {}, style: { setProperty: vi.fn() } };
  vi.stubGlobal("document", { documentElement: root });
  renderToString(<PreferencesProvider>{null}</PreferencesProvider>);
  expect(root.dataset).toEqual({});
  expect(root.style.setProperty).not.toHaveBeenCalled();
});

test("only native theme mode and effective locale changes sync after mount", async () => {
  // The probe renders no elements. Only the React root and event targets are needed.
  const dark = Object.assign(new EventTarget(), { matches: false });
  const reduce = Object.assign(new EventTarget(), { matches: false });
  const html = { dataset: {}, style: { setProperty: vi.fn() } };
  const doc = Object.assign(new EventTarget(), { nodeType: 9, documentElement: html });
  const container = Object.assign(new EventTarget(), { nodeType: 1, tagName: "DIV", ownerDocument: doc });
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", Object.assign(new EventTarget(), {
    document: doc,
    HTMLIFrameElement: class {},
    localStorage: storage(),
    matchMedia: (query: string) => query.includes("color-scheme") ? dark : reduce,
  }));
  vi.stubGlobal("navigator", { language: "en-US" });
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  let prefs!: ReturnType<typeof usePreferences>;
  function Probe() {
    prefs = usePreferences();
    return null;
  }
  const root = createRoot(container as unknown as HTMLElement);
  try {
    await act(() => root.render(<StrictMode><PreferencesProvider><Probe /></PreferencesProvider></StrictMode>));
    expect(syncNativePreferences).toHaveBeenCalledWith("system", "en");
    await act(() => {
      dark.matches = true;
      dark.dispatchEvent(new Event("change"));
      reduce.matches = true;
      reduce.dispatchEvent(new Event("change"));
    });
    expect(prefs.reducedMotion).toBe(true);
    expect(html.dataset).toMatchObject({ theme: "dark", motion: "system" });
    await act(() => {
      reduce.matches = false;
      reduce.dispatchEvent(new Event("change"));
    });
    expect(prefs.reducedMotion).toBe(false);
    await act(() => prefs.updatePreferences({
      fontSize: "xl", density: "compact", motion: "reduce",
    }));
    expect(html.dataset).toMatchObject({ density: "compact", motion: "reduce" });
    expect(prefs.reducedMotion).toBe(true);
    expect(loadPreferences()).toEqual(prefs.preferences);
    expect(syncNativePreferences).toHaveBeenCalledTimes(1);

    vi.stubGlobal("navigator", { language: "zh-Hans" });
    await act(() => { window.dispatchEvent(new Event("languagechange")); });
    expect(html).toMatchObject({ lang: "zh-CN" });
    await act(() => prefs.updatePreferences({ locale: "zh-CN" }));
    await act(() => prefs.updatePreferences({ theme: "dark" }));
    expect(vi.mocked(syncNativePreferences).mock.calls).toEqual([
      ["system", "en"], ["system", "zh-CN"], ["dark", "zh-CN"],
    ]);
    await act(() => prefs.resetPreferences());
    expect(loadPreferences()).toEqual(DEFAULT_PREFERENCES);
    expect(prefs.reducedMotion).toBe(false);
  } finally {
    await act(() => root.unmount());
  }
});
