import { vi } from "vitest";
import { keyboardHost } from "./keyboardHost";

/** Supply the geometry and row-key selectors used by TimelineV2's real reading bridge. */
export async function roomTimelineHost() {
  const ui = await keyboardHost();
  const create = ui.doc.createElement;
  ui.doc.createElement = tag => {
    const node = create(tag);
    Object.assign(node.style, { removeProperty: vi.fn() });
    Object.assign(node, { getBoundingClientRect: () => ({ top: 200, height: 20 }) });
    return node;
  };
  const select = ui.container.querySelector.bind(ui.container);
  // The small Host selector parser splits JSON row keys at commas/brackets.
  ui.container.querySelector = selector => selector.startsWith('[data-row-key="')
    ? ui.container.all().find(node => node.getAttribute("data-row-key") === selector.slice(15, -2)) ?? null
    : select(selector);
  const scrollTo = vi.fn();
  Object.assign(ui.container, {
    scrollTo, scrollTop: 0, clientHeight: 100, scrollHeight: 500, getBoundingClientRect: () => ({ top: 0 }),
  });
  vi.stubGlobal("CSS", { escape: (key: string) => key });
  return { ...ui, scrollTo };
}
