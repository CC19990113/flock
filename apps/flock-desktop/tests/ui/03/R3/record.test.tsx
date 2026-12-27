import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import { api } from "../../../../src/api";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { assertMessageParity, DesktopProvider, type Desktop } from "../../../../src/runtime";
import { WorkRecord, type WorkRecordProps } from "../../../../src/features/rooms/record/view";
import { recordMessages } from "../../../../src/features/rooms/record/view/messages";
import { callA, resultA, text, thought } from "./cases";

function render(props: Partial<WorkRecordProps>, language = "en-US") {
  vi.stubGlobal("navigator", { language });
  const desktop: Desktop = {
    scopeId: 1, route: { tab: "rooms" }, online: true, paused: false, sleeping: false,
    subscribeWs() { throw new Error("Work records must not subscribe to the transport"); },
    navigate: vi.fn(),
  };
  return renderToStaticMarkup(
    <PreferencesProvider>
      <DesktopProvider value={desktop}>
        <WorkRecord roomId="room" recordKey="row" streaming {...props} />
      </DesktopProvider>
    </PreferencesProvider>
  );
}

it("keeps the bilingual record dictionary in sync and renders text as plain multiline content", () => {
  assertMessageParity(recordMessages["zh-CN"], recordMessages.en);
  const markup = render({ steps: [text, { ...text }, { ...text, seq: 5, text: "<em>plain</em>" }] }, "zh-CN");
  expect(markup).toContain("执行轨迹");
  expect(markup).toContain("2 步");
  expect(markup).toContain(text.text);
  expect(markup).toContain("&lt;em&gt;plain&lt;/em&gt;");
  expect(markup).not.toContain("<em>");
});

it("exposes the live tail and the enclosing record as expanded keyboard controls", () => {
  const markup = render({ steps: [thought] });
  expect(markup).toContain("Working trace");
  expect(markup).toContain("1 step");
  expect(markup).toContain("Thinking...");
  expect(markup.match(/aria-expanded="true"/g)).toHaveLength(2);
  expect(markup.match(/aria-controls=/g)).toHaveLength(2);
});

it("renders a single paired tool with full, focusable output, input and a visible failure", () => {
  const output = "line\n".repeat(2000) + "last line";
  const failed = { ...resultA, is_error: true, tool_output: output };
  const markup = render({ steps: [callA, failed, { ...failed }] });
  expect(markup).toContain("1 step");
  expect(markup).toContain("Failed");
  expect(markup).toContain("a.txt");
  expect(markup).toContain(output);
  expect(markup.match(/role="region"/g)).toHaveLength(2);
  expect(markup.match(/tabindex="0"/gi)).toHaveLength(2);
});

it("distinguishes running, completed with empty output, and no live record", () => {
  expect(render({ steps: [callA] })).toContain("Running...");
  const completed = render({ steps: [callA, resultA] });
  expect(completed).toContain("Completed");
  expect(completed).toContain("(empty)");
  expect(completed).not.toContain("Running...");
  expect(render({ steps: [] })).toBe("");
});

it("starts historical records closed and keeps the same normalized count for supplied steps", () => {
  const read = vi.spyOn(api, "getMessageWorkRecord");
  const historical = { streaming: false, messageId: "final" };
  expect(render(historical)).toContain('aria-expanded="false"');
  const markup = render({ ...historical, steps: [callA, resultA, text] });
  expect(markup).toContain("Work log");
  expect(markup).toContain("2 steps");
  expect(markup).not.toContain("a.txt");
  expect(read).not.toHaveBeenCalled();
});
