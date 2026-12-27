import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, vi } from "vitest";

// The desktop suite runs in Node. Supply the small host surface used by React
// for mounting hooks and the title bar, without a browser or network access.
export function createHost() {
  const doc = Object.assign(new EventTarget(), {
    nodeType: 9, hidden: false, hasFocus: (): boolean => true,
    documentElement: { dataset: {} },
    createElement: (tag: string) => new ElementStub(tag),
    createElementNS: (_namespace: string, tag: string) => doc.createElement(tag),
    createTextNode: (text: string) => ({ nodeType: 3, textContent: text }),
  });
  class ElementStub extends EventTarget {
    nodeType = 1;
    ownerDocument = doc;
    style = {};
    attrs = new Map<string, string>();
    children: ElementStub[] = [];
    constructor(public tagName: string) { super(); }
    setAttribute(name: string, value: string) { this.attrs.set(name, value); }
    removeAttribute(name: string) { this.attrs.delete(name); }
    appendChild(child: ElementStub) { this.children.push(child); }
    removeChild(child: ElementStub) { this.children.splice(this.children.indexOf(child), 1); }
    insertBefore(child: ElementStub, before: ElementStub) {
      this.children.splice(this.children.indexOf(before), 0, child);
    }
    hasClass(name: string): boolean {
      return this.attrs.get("class") === name || this.children.some(child => child.hasClass?.(name));
    }
  }
  const win = Object.assign(new EventTarget(), {
    document: doc, HTMLIFrameElement: class {}, location: { search: "" }, devicePixelRatio: 1,
  });
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", win);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const container = new ElementStub("DIV");
  const root = createRoot(container as unknown as HTMLElement);
  const unmount = () => act(() => root.unmount());
  cleanup = unmount;
  return { doc, win, container, render: (node: ReactNode) => act(async () => root.render(node)) };
}

let cleanup: (() => void) | undefined;
afterEach(() => {
  cleanup?.();
  cleanup = undefined;
  vi.useRealTimers();
});
