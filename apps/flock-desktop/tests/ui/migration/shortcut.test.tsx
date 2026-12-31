import { renderToStaticMarkup } from "react-dom/server";
import type { ReactNode } from "react";
import { expect, test, vi } from "vitest";

const root = vi.hoisted(() => ({ render: vi.fn(), unmount: vi.fn() }));
vi.mock("react-dom/client", () => ({ createRoot: () => root }));
vi.mock("../../../src/api", () => ({ isTauriEnv: () => false }));

test("shortcut opens the live settings center dialog only on request and cleans up on close", async () => {
  const host = new EventTarget();
  const getItem = vi.fn(() => null);
  vi.stubGlobal("window", Object.assign(host, { localStorage: { getItem } }));
  await import("../../../src/features/migration/MigrationSection");
  let active = false;
  let nested = false;
  const dialog = Object.assign(new EventTarget(), {
    dataset: {}, setAttribute: vi.fn(), showModal: vi.fn(), remove: vi.fn(),
    close(this: EventTarget) { this.dispatchEvent(new Event("close")); },
  });
  vi.stubGlobal("document", {
    querySelector: (selector: string) => selector.includes("settings-center") ? active : nested,
    getElementById: () => null,
    documentElement: { lang: "zh-CN" },
    createElement: () => dialog,
    body: { append: vi.fn() },
  });
  function chord(shiftKey = true) {
    const event = Object.assign(new Event("keydown", { cancelable: true }), {
      code: "KeyM", shiftKey, ctrlKey: true,
    });
    host.dispatchEvent(event);
    return event.defaultPrevented;
  }
  expect(chord()).toBe(false);
  active = true;
  expect(chord(false)).toBe(false);
  nested = true;
  expect(chord()).toBe(false);
  expect(getItem).not.toHaveBeenCalled();
  nested = false;
  expect(chord()).toBe(true);
  expect(dialog.showModal).toHaveBeenCalledOnce();
  expect(getItem).toHaveBeenCalledTimes(2);
  expect(renderToStaticMarkup(root.render.mock.calls[0][0] as ReactNode)).toContain("偏好迁移");
  dialog.close();
  expect(root.unmount).toHaveBeenCalledOnce();
  expect(dialog.remove).toHaveBeenCalledOnce();
});
