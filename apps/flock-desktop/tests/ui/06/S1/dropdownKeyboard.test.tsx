import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import { SelectDropdown } from "../../../../src/components/ui/Dropdown";

vi.mock("../../../../src/PreferencesContext", () => ({
  usePreferences: () => ({ resolvedLocale: "en" }),
}));

// Keep the controlled Popover state and both keyboard handlers, omit portal layout.
type Key = ReturnType<typeof keyboard>;
let expanded: boolean;
let trigger: (event: Key) => void;
let escapeLayer: (event: Key) => void;
vi.mock("radix-ui", () => ({
  Popover: {
    Root: ({ children, open }: { children: ReactNode; open: boolean }) => {
      expanded = open;
      return children;
    },
    Trigger: ({ onKeyDown }: { onKeyDown: typeof trigger }) => {
      trigger = onKeyDown;
      return null;
    },
    Portal: ({ children }: { children: ReactNode }) => children,
    Content: ({ onEscapeKeyDown }: { onEscapeKeyDown: typeof escapeLayer }) => {
      escapeLayer = onEscapeKeyDown;
      return null;
    },
  },
}));

function keyboard(key: string) {
  return { key, nativeEvent: { isComposing: false }, timeStamp: 1, repeat: false,
    preventDefault: vi.fn(), stopPropagation: vi.fn() };
}

let root: ReturnType<typeof createRoot>;
afterEach(async () => { await act(() => root.unmount()); });

async function setup() {
  const doc = Object.assign(new EventTarget(), { nodeType: 9, getElementById: () => null });
  const host = Object.assign(new EventTarget(), { nodeType: 1, tagName: "DIV", ownerDocument: doc });
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", { document: doc, HTMLIFrameElement: class {} });
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  root = createRoot(host as unknown as HTMLElement);
  const onChange = vi.fn();
  const options = ["a", "b", "c"].map(value => ({ value, label: value }));
  await act(() => root.render(<SelectDropdown options={options} value="a" onChange={onChange} />));
  return onChange;
}

async function press(key: string, consumed = true, handler = trigger) {
  const event = keyboard(key);
  await act(() => handler(event));
  expect(event.preventDefault).toHaveBeenCalledTimes(Number(consumed));
  expect(event.stopPropagation).toHaveBeenCalledTimes(Number(consumed));
}

it("consumes navigation and confirms the active option without leaking global shortcuts", async () => {
  const onChange = await setup();
  for (const confirm of ["Enter", " ", "Space", "Spacebar"]) {
    await press("Home");
    expect(expanded).toBe(true);
    await press("ArrowDown");
    await press("ArrowUp");
    await press("ArrowRight");
    await press("End");
    await press("ArrowLeft");
    await press(confirm);
    expect(onChange).toHaveBeenLastCalledWith("b");
    expect(expanded).toBe(false);
  }
  expect(onChange).toHaveBeenCalledTimes(4);
});

it("does not open, commit or dismiss a layer for consumed or composing keys", async () => {
  const onChange = await setup();
  for (const flags of [{ defaultPrevented: true }, { keyCode: 229 }, { isComposing: true }]) {
    const event = (key: string) => ({ ...keyboard(key), ...flags, nativeEvent: flags });
    await act(() => trigger(event("Enter")));
    expect(expanded).toBe(false);
    await press("End");
    await act(() => trigger(event("Enter")));
    await act(() => escapeLayer(event("Escape")));
    expect(onChange).not.toHaveBeenCalled();
    expect(expanded).toBe(true);
    await press("Escape", true, escapeLayer);
  }
});

it("owns Escape while open on both the trigger and the Radix layer, leaves Tab native", async () => {
  const onChange = await setup();
  await press("Enter");
  await press("Escape");
  expect(expanded).toBe(false);
  await press("Escape", false);
  await press("ArrowUp");
  await press("Escape", true, escapeLayer);
  expect(expanded).toBe(false);
  await press(" ");
  await press("Tab", false);
  expect(expanded).toBe(false);
  await press("Tab", false);
  expect(onChange).not.toHaveBeenCalled();
});
