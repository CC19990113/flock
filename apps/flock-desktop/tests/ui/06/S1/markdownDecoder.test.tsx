import { act } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import {
  decodeInspectorEventResponse, decodeInspectorSessionResponse, isInspectorAnchorMismatch,
  previewRawEvent, RAW_PREVIEW_CHARS, safeJsonStringify,
} from "../../../../src/components/memory/inspectorDecoder";
import { MarkdownLite, parseMarkdownLite } from "../../../../src/components/memory/MarkdownLite";
import { raw, session, windowPage } from "./cases";

const target = {
  ...session, node: "hub-e", title: "Test", rowKey: "row", aroundSeq: 12,
  anchorStartSeq: 10, anchorEndSeq: 14,
};

describe("inspector response boundary", () => {
  it("normalizes omitted operations, permits repeated seqs and validates every rendered field", () => {
    expect(decodeInspectorSessionResponse({ ...windowPage, operation: undefined }, target))
      .toEqual({ ok: true, data: windowPage });
    const entry = windowPage.entries[0];
    for (const bad of [
      null, {}, { operation: "search" }, { entries: {} }, { entries: [null] },
      ...[{ text: [] }, { kind: "" }, { clipped: 0 }, { seq: NaN }, { time: "1" },
        { folded: {} }, { eventSeq: -1 }, { turn: [] }, { toolSummary: { path: {} } },
        { toolSummary: { exitCode: [] } }].map(fields => ({ entries: [{ ...entry, ...fields }] })),
      { window: null }, { window: { ...windowPage.window, foldTools: 1 } },
      { window: { ...windowPage.window, endSeq: 2 } },
      { window: { ...windowPage.window, boundedEndSeq: "5" } },
      { nextSeq: false }, { prevSeq: 0.5 }, { truncated: "yes" }, { usedChars: -1 },
      { budgetChars: Infinity }, { children: [1] }, { session: { ...session, source: {} } },
    ]) {
      const value = bad && Object.keys(bad).length ? { ...windowPage, ...bad } : bad;
      expect(decodeInspectorSessionResponse(value)).toMatchObject({ ok: false, retryable: true });
    }
  });

  it("checks session, node, source, requested event and the current anchor separately", () => {
    expect(decodeInspectorEventResponse({ ...raw, operation: undefined }, target, 11))
      .toEqual({ ok: true, data: raw });
    for (const patch of [{ sessionId: "other" }, { node: "hub-w" }, { source: "other" }]) {
      const other = { ...target, ...patch };
      expect(decodeInspectorSessionResponse(windowPage, other).ok).toBe(false);
      expect(decodeInspectorEventResponse(raw, other).ok).toBe(false);
      expect(isInspectorAnchorMismatch(windowPage, other)).toBe(true);
    }
    expect(decodeInspectorSessionResponse({ ...windowPage, nodeId: "hub-w", peerPrefix: "hub-e" }, target).ok)
      .toBe(false);
    expect(decodeInspectorEventResponse(raw, target, 42).ok).toBe(false);
    for (const patch of [{ operation: "session" }, { event: null }, { before: [{}] },
      { event: { ...raw.event, time: "later" } }, { after: "bad" }]) {
      expect(decodeInspectorEventResponse({ ...raw, ...patch })).toMatchObject({ ok: false, retryable: true });
    }
    expect(isInspectorAnchorMismatch(windowPage, target)).toBe(false);
    expect(isInspectorAnchorMismatch(windowPage, target, true)).toBe(true);
    expect(isInspectorAnchorMismatch(windowPage, { ...target, aroundSeq: 13 })).toBe(true);
    expect(isInspectorAnchorMismatch(windowPage, { ...target, aroundSeq: null })).toBe(true);
  });

  it("rejects circular, deep and unserializable values and previews an intact prefix", () => {
    const cycle: unknown[] = [];
    cycle.push(cycle);
    let deep = {};
    for (let i = 0; i < 5000; i++) deep = { child: deep };
    for (const value of [cycle, deep, undefined, 1n]) {
      expect(safeJsonStringify(value)).toMatchObject({ ok: false, error: expect.stringMatching(/JSON/) });
    }
    const shared = { value: 1 };
    expect(safeJsonStringify([shared, shared])).toEqual({ ok: true, data: JSON.stringify([shared, shared], null, 2) });
    const prefix = "a".repeat(RAW_PREVIEW_CHARS - 1);
    const full = prefix + "🌍!";
    expect(previewRawEvent({ ...raw.event, data: undefined, record: full }))
      .toMatchObject({ ok: true, truncated: true, totalChars: full.length, preview: prefix, full });
    expect(previewRawEvent({ ...raw.event, data: "abc" }, 3)).toMatchObject({ truncated: false, preview: "abc" });
  });
});

function render(text: string, highlightTerms?: string[]) {
  return renderToStaticMarkup(<MarkdownLite text={text} highlightTerms={highlightTerms} />);
}

it("builds and renders 1,000,000 repeated **x characters within 100 ms", () => {
  const text = "**x".repeat(333_333) + "*";
  expect(text.length).toBe(1_000_000);
  const start = performance.now();
  const tree = parseMarkdownLite({ text });
  const parsed = performance.now();
  const html = renderToStaticMarkup(tree);
  const end = performance.now();
  console.log(`MarkdownLite 1M parse=${(parsed - start).toFixed(3)}ms render=${(end - parsed).toFixed(3)}ms total=${(end - start).toFixed(3)}ms`);
  expect(end - start).toBeLessThan(100);
  expect(html).toContain(text);
  expect(html).not.toContain("<strong");
  expect(render(text)).toBe(html);
});

it("falls back with the original text on inline, block, list and highlight exhaustion", () => {
  for (const text of ["**x".repeat(60_000), "---\n".repeat(300), "- a\n".repeat(3000), "ab".repeat(1000)]) {
    expect(render(text, ["ab"])).toContain(`<p class="gm-md-p">${text}</p>`);
  }
  expect(render("**unfinished\n`unfinished")).toContain("**unfinished\n`unfinished");
  expect(render("```ts\nunfinished")).toContain("```ts\nunfinished");
});

it("keeps protocol, HTML, entity and event attribute samples inert", () => {
  const text = '<img src=x onerror="run()"> <script>demo</script> &lt;b&gt; ' +
    '[open](javascript:run()) [text](data:text/html,hello) <a href="file:///demo" onclick="go()">x</a>';
  const html = render(text);
  expect(html).not.toMatch(/<(?:a|img|script)\b|<[^>]*\s(?:href|src|on\w+)=/i);
  expect(html).toContain("&lt;img src=x onerror=&quot;run()&quot;&gt;");
  expect(html).toContain("&amp;lt;b&amp;gt;");
  expect(html).toContain("[open](javascript:run())");
  expect(html).toContain("data:text/html,hello");
});

it("preserves lists, quotes, fences, literal highlights and consecutive heading levels", () => {
  const html = render("# A\n## B\n### C\n#### D\n**a.b** `x`\n- one\n1. two\n> note\n```ts\n<x>\n```", ["a.b"]);
  expect(html.match(/<h\d/g)).toEqual(["<h2", "<h3", "<h4", "<h5"]);
  expect(render("#### A\n#### B\n# C\n### D").match(/<h\d/g)).toEqual(["<h2", "<h2", "<h2", "<h3"]);
  expect(html).toContain('<strong class="gm-md-strong"><mark class="sg-highlight">a.b</mark></strong>');
  for (const part of ["<ul", "<ol", "<blockquote", "gm-md-inline-code", "<code>&lt;x&gt;</code>", 'role="status" aria-live="polite"']) {
    expect(html).toContain(part);
  }
});

// Minimal React DOM host for the copy lifecycle in the Node test environment.
it("removes the fallback textarea on failure, replaces timers and ignores late clipboard results", async () => {
  const area = { style: {}, select: vi.fn(), remove: vi.fn() };
  const appendChild = vi.fn();
  const execCommand = vi.fn().mockImplementationOnce(() => { throw Error("copy failed"); }).mockReturnValue(true);
  let button: EventTarget;
  function element(name: string) {
    const node = Object.assign(new EventTarget(), {
      nodeType: 1, tagName: name.toUpperCase(), ownerDocument: document,
      appendChild() {}, insertBefore() {}, removeChild() {}, setAttribute() {}, removeAttribute() {},
    });
    if (name === "button") button = node;
    return node;
  }
  const doc = Object.assign(new EventTarget(), {
    nodeType: 9, body: { appendChild }, execCommand,
    createElement: (name: string) => name === "textarea" ? area : element(name),
    createElementNS: (_: string, name: string) => element(name),
  });
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", { document: doc, HTMLIFrameElement: class {} });
  vi.stubGlobal("navigator", {});
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const container = element("div");
  const root = createRoot(container as unknown as HTMLElement);
  const copy = () => act(async () => {
    const event = new Event("click", { bubbles: true });
    Object.defineProperty(event, "target", { value: button });
    container.dispatchEvent(event);
  });
  try {
    await act(() => root.render(<MarkdownLite text={"```\ncopy me\n```"} />));
    await copy();
    expect(appendChild).toHaveBeenCalledWith(area);
    expect(area.remove).toHaveBeenCalledOnce();
    expect(vi.getTimerCount()).toBe(0);
    await copy();
    await copy();
    expect(area.remove).toHaveBeenCalledTimes(3);
    expect(vi.getTimerCount()).toBe(1);
    await act(() => root.render(null));
    expect(vi.getTimerCount()).toBe(0);

    let finish!: () => void;
    const pending = new Promise<void>(resolve => { finish = resolve; });
    vi.stubGlobal("navigator", { clipboard: { writeText: vi.fn(() => pending) } });
    await act(() => root.render(<MarkdownLite text={"```\nlater\n```"} />));
    await copy();
    expect(navigator.clipboard.writeText).toHaveBeenCalledWith("later");
    await act(() => root.render(null));
    await act(async () => { finish(); await pending; });
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    await act(() => root.unmount());
    vi.useRealTimers();
  }
});
