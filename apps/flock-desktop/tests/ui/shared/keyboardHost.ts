import { act, type ReactNode } from "react";
import { afterEach, expect, vi } from "vitest";
import type { Root } from "react-dom/client";

// Minimal React DOM host for the Node suite. Dispatch through the delegated
// handlers so keyboard tests also exercise state updates and unmounts.
export class Host extends EventTarget {
  readonly ownerDocument = document;
  readonly nodeType: number;
  readonly children: Host[] = [];
  readonly attrs = new Map<string, string>();
  readonly style = { setProperty: vi.fn() };
  parent: Host | null = null;
  scrollIntoView = vi.fn();
  select = vi.fn();
  get dataset() { return { nodeIndex: this.getAttribute("data-node-index"), memoryRow: this.getAttribute("data-memory-row") }; }
  get classList() { return { contains: (name: string) => this.getAttribute("class")?.split(" ").includes(name) }; }
  get isConnected(): boolean { return (this as unknown) === document.body || !!this.parent?.isConnected; }
  get hidden() { return this.attrs.has("hidden"); }
  hasAttribute(name: string) { return this.attrs.has(name); }
  click() {
    const event = new Event("click", { bubbles: true, cancelable: true });
    Object.defineProperty(event, "target", { value: this });
    document.body.dispatchEvent(event);
  }
  showModal() { this.setAttribute("open", ""); }
  close() { this.removeAttribute("open"); }
  contains(node: unknown) { return this.all().some(n => n === node); }
  getBoundingClientRect() { return { height: 100 }; }
  matches(selector: string): boolean {
    return selector.split(",").some(part => {
      const s = part.trim();
      if (s.startsWith(".")) return this.classList.contains(s.slice(1));
      if (s === ":disabled") return this.attrs.has("disabled");
      if (s.includes(":enabled") && this.attrs.has("disabled")) return false;
      if (s.includes(":not([tabindex='-1'])") && this.attrs.get("tabindex") === "-1") return false;
      if (s.startsWith("[")) {
        const [key, value] = s.slice(1, s.indexOf("]")).replace(/['"]/g, "").split("=");
        return this.attrs.has(key) && (!value || this.attrs.get(key) === value);
      }
      return s.split(":")[0] === this.tagName.toLowerCase();
    });
  }
  closest(selector: string): Host | null { return this.matches(selector) ? this : this.parent?.closest(selector) ?? null; }
  querySelectorAll(selector: string) { return this.all().slice(1).filter(node => node.matches(selector)); }
  querySelector(selector: string) { return this.querySelectorAll(selector)[0] ?? null; }
  nodeValue = "";
  value = "";
  checked = false;
  type = "text";
  selected = false;

  constructor(readonly tagName: string) {
    super();
    this.nodeType = tagName === "#text" ? 3 : 1;
  }
  get nodeName() { return this.tagName; }
  get textContent(): string { return this.nodeValue + this.children.map(n => n.textContent).join(""); }
  set textContent(value: string) { this.nodeValue = value; this.children.length = 0; }
  // React initializes a newly mounted textarea via its default text.
  set defaultValue(value: string) { if (this.tagName === "TEXTAREA") this.textContent = value; }
  get defaultValue() { return this.textContent; }
  get options() { return this.children; }
  setAttribute(name: string, value: string) { this.attrs.set(name, String(value)); }
  getAttribute(name: string) { return this.attrs.get(name); }
  removeAttribute(name: string) { this.attrs.delete(name); }
  appendChild(node: Host) { this.insertBefore(node, null); }
  removeChild(node: Host) {
    if (node.contains(document.activeElement)) Object.assign(document, { activeElement: document.body });
    node.parent = null;
    this.children.splice(this.children.indexOf(node), 1);
  }
  insertBefore(node: Host, before: Host | null) {
    if (this.children.includes(node)) this.removeChild(node);
    node.parent = this;
    this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, node);
  }
  focus() { Object.assign(document, { activeElement: this }); }
  all(): Host[] { return [this, ...this.children.flatMap(n => n.all())]; }
}

let root: Root | undefined;
export async function unmount() {
  await act(() => root?.unmount());
  root = undefined;
}
afterEach(unmount);

export async function keyboardHost() {
  const createElement = (tag: string) => new Host(tag.toUpperCase());
  const doc = Object.assign(new EventTarget(), {
    nodeType: 9, createElement, oninput: null, hasFocus: () => true,
    documentElement: { dataset: {}, style: { setProperty: vi.fn() } },
    querySelector: (s: string) => container.querySelector(s),
    querySelectorAll: (s: string) => container.querySelectorAll(s),
    createElementNS: (_ns: string, tag: string) => createElement(tag),
    createTextNode: (text: string) => Object.assign(new Host("#text"), { nodeValue: text }),
    getElementById: (id: string) => container.all().find(n => n.attrs.get("id") === id),
  });
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", Object.assign(new EventTarget(), {
    document: doc, innerWidth: 760, HTMLIFrameElement: class {}, location: { protocol: "http:" }, setTimeout, clearTimeout,
  }));
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("getComputedStyle", () => ({ animationName: "none", display: "block" }));
  vi.stubGlobal("requestAnimationFrame", vi.fn(() => 0));
  vi.stubGlobal("cancelAnimationFrame", vi.fn());
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("HTMLElement", Host);
  vi.stubGlobal("Element", Host);
  vi.stubGlobal("navigator", { language: "en-US", userAgent: "Node" });
  const container = createElement("div");
  Object.assign(doc, { body: container, activeElement: container });
  const { createRoot } = await import("react-dom/client");
  root = createRoot(container as unknown as HTMLElement);
  const render = (node: ReactNode) => act(async () => root!.render(node));
  const nodes = (tag: string) => container.all().filter(n => n.tagName === tag.toUpperCase());
  const role = (name: string) => container.all().filter(n => n.attrs.get("role") === name);
  const button = (text: string) => nodes("button").find(n => n.textContent === text)!;
  const field = (label: string) => {
    const target = nodes("label").find(n => n.textContent === label)!;
    return doc.getElementById(target.attrs.get("for")!)!;
  };
  const fire = (target: Host, name: string, key?: string) => act(async () => {
    expect(target.attrs.has("disabled")).toBe(false);
    const event = new Event(name, { bubbles: true, cancelable: true });
    Object.defineProperty(event, "target", { value: target });
    container.dispatchEvent(Object.assign(event, { key }));
  });
  const press = async (target: Host, key: string, flags: Partial<KeyboardEvent> = {}) => {
    const event = new Event("keydown", { bubbles: true, cancelable: true });
    Object.defineProperty(event, "target", { value: target });
    const { defaultPrevented, ...options } = flags;
    if (defaultPrevented) event.preventDefault();
    await act(async () => {
      container.dispatchEvent(Object.assign(event, { key, ...options }));
      if (!event.cancelBubble) window.dispatchEvent(event);
    });
    return event;
  };
  const click = (text: string) => fire(button(text), "click");
  const change = (label: string, value: string) => {
    const input = field(label);
    input.value = value;
    return fire(input, input.tagName === "SELECT" ? "change" : "input");
  };
  return { doc, container, render, press, nodes, role, button, field, fire, click, change };
}
