import type { MouseEvent } from "react";
import { invoke } from "@tauri-apps/api/core";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { isTauriEnv } from "../../../src/api";
import { handleExternalLinkClick, openExternalUrl } from "../../../src/lib/externalUrl";

vi.mock("../../../src/api", () => ({ isTauriEnv: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const href = "https://example.com/docs/";

function click(overrides: Partial<MouseEvent<HTMLAnchorElement>> = {}) {
  return {
    button: 0,
    currentTarget: { href },
    preventDefault: vi.fn(),
    ...overrides,
  } as MouseEvent<HTMLAnchorElement>;
}

beforeEach(() => {
  vi.mocked(isTauriEnv).mockReturnValue(true);
  vi.stubGlobal("window", { open: vi.fn() });
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

it("opens the anchor href through Tauri on a plain left click", async () => {
  const event = click();
  handleExternalLinkClick(event);

  expect(event.preventDefault).toHaveBeenCalledOnce();
  await vi.dynamicImportSettled();
  expect(invoke).toHaveBeenCalledExactlyOnceWith("open_external_url", { url: href });
  expect(window.open).not.toHaveBeenCalled();
});

it("prefers the supplied opener and explicit URL for the title bar", async () => {
  const event = click();
  const open = vi.fn();
  const url = "https://example.com/docs/en/";
  handleExternalLinkClick(event, url, open);

  await vi.dynamicImportSettled();
  expect(event.preventDefault).toHaveBeenCalledOnce();
  expect(open).toHaveBeenCalledExactlyOnceWith(url);
  expect(invoke).not.toHaveBeenCalled();
  expect(window.open).not.toHaveBeenCalled();
});

it.each([
  { tauri: true, overrides: { metaKey: true } },
  { tauri: true, overrides: { ctrlKey: true } },
  { tauri: true, overrides: { shiftKey: true } },
  { tauri: true, overrides: { altKey: true } },
  { tauri: true, overrides: { button: 1 } },
  { tauri: true, overrides: { button: 2 } },
  { tauri: false, overrides: {} },
])("preserves native clicks (Tauri $tauri, $overrides)", async ({ tauri, overrides }) => {
  vi.mocked(isTauriEnv).mockReturnValue(tauri);
  const event = click(overrides);
  handleExternalLinkClick(event);

  await vi.dynamicImportSettled();
  expect(event.preventDefault).not.toHaveBeenCalled();
  expect(invoke).not.toHaveBeenCalled();
  expect(window.open).not.toHaveBeenCalled();
});

it("respects a native refusal without opening a browser", async () => {
  vi.mocked(invoke).mockRejectedValueOnce(new Error("failed to open URL"));

  await expect(openExternalUrl(href)).rejects.toThrow("failed to open URL");
  expect(invoke).toHaveBeenCalledExactlyOnceWith("open_external_url", { url: href });
  expect(window.open).not.toHaveBeenCalled();
});

it("opens directly in the browser when called without a click", async () => {
  vi.mocked(isTauriEnv).mockReturnValue(false);

  await openExternalUrl(href);

  expect(invoke).not.toHaveBeenCalled();
  expect(window.open).toHaveBeenCalledExactlyOnceWith(href, "_blank", "noopener,noreferrer");
});

it.each(["http://example.com", "https:///docs", "https://example.com:0", "https://example.com/a b", "https://example.com\\docs"])("rejects invalid browser addresses (%s)", async (url) => {
  vi.mocked(isTauriEnv).mockReturnValue(false);
  await expect(openExternalUrl(url)).rejects.toThrow();
  expect(window.open).not.toHaveBeenCalled();
});
