import { renderToStaticMarkup } from "react-dom/server";
import type { ReactNode } from "react";
import { expect, test, vi } from "vitest";
import { PreferencesProvider } from "../../../src/PreferencesContext";
import type { Resource } from "../../../src/contracts/desktop";
import { assertMessageParity } from "../../../src/runtime/locale";
import * as ui from "../../../src/components/ui";
import { moveOption } from "../../../src/components/ui/Dropdown";
import { paneColumns } from "../../../src/components/ui/SplitPane";
import { uiMessages } from "../../../src/components/ui/messages";
import { MultiSelectDropdown, SelectDropdown } from "../../../src/components/Dropdown";
import { PeerAvatar } from "../../../src/components/PeerAvatar";

function render(children: ReactNode) {
  vi.stubGlobal("navigator", { language: "en-US" });
  return renderToStaticMarkup(<PreferencesProvider>{children}</PreferencesProvider>);
}

test("the UI barrel retains both legacy paths and bilingual message parity", () => {
  expect(ui.PeerAvatar).toBe(PeerAvatar);
  expect(ui.SelectDropdown).toBe(SelectDropdown);
  expect(ui.MultiSelectDropdown).toBe(MultiSelectDropdown);
  assertMessageParity(uiMessages["zh-CN"], uiMessages.en);
  for (const control of [
    ui.Button, ui.IconButton, ui.Field, ui.Badge, ui.Segmented, ui.Tabs, ui.Toolbar, ui.SplitPane,
    ui.Dialog, ui.Drawer, ui.DataTable, ui.AsyncState, ui.ProgressBar, ui.CodeBlock, ui.PeerIdentity,
    ui.ModalDialog, ui.ConfirmDialog, ui.UiTooltipProvider, ui.UiTooltip, ui.UiSwitch, ui.Collapsible,
  ]) expect(control).toBeDefined();
});

test("native button attributes, busy state and accessible names survive composition", () => {
  const markup = render(
    <ui.Toolbar aria-label="Actions">
      <ui.Button type="submit" busy name="save">Save</ui.Button>
      <ui.IconButton aria-label="Dismiss">×</ui.IconButton>
    </ui.Toolbar>
  );
  expect(markup).toContain('role="toolbar"');
  expect(markup).toContain('type="submit"');
  expect(markup).toContain('name="save"');
  expect(markup).toContain('aria-busy="true"');
  expect(markup).toContain("disabled");
  expect(markup).toContain('aria-label="Dismiss"');
  expect(() => render(<ui.IconButton aria-label=" " />)).toThrow(/aria-label/);
});

test("fields associate both hint and error without removing prior descriptions", () => {
  const markup = render(
    <ui.Field htmlFor="target" label="Target" hint="Address" error="Required">
      <input aria-describedby="existing" />
    </ui.Field>
  );
  expect(markup).toContain('for="target"');
  expect(markup).toContain('id="target"');
  expect(markup).toContain('aria-invalid="true"');
  expect(markup).toMatch(/aria-describedby="existing [^"]+-hint [^"]+-error"/);
  expect(markup).toContain('role="alert"');
});

test("async states distinguish true empty, stale results, refreshing and first failure", () => {
  const retry = vi.fn(async () => {});
  const resource: Resource<number> = { data: null, status: "loading", refreshing: false, error: null, retry };
  function show(patch: Partial<Resource<number>>) {
    return render(
      <ui.AsyncState resource={{ ...resource, ...patch }} empty="Empty list">
        {count => <span>Items {count}</span>}
      </ui.AsyncState>
    );
  }
  expect(show({})).toContain("Loading");
  expect(show({ status: "empty", data: 0 })).toContain("Empty list");
  expect(show({ status: "ready", data: 0 })).toContain("Items 0");
  const slow = show({ status: "ready", data: 3, refreshing: true });
  expect(slow).toContain("Items 3");
  expect(slow).toContain("Refreshing");
  const failed = show({ status: "error", error: new Error("offline") });
  expect(failed).toContain("offline");
  expect(failed).toContain("Retry");
  expect(failed).not.toContain("Empty list");
  const stale = show({ status: "error", data: 3 });
  expect(stale).toContain("Items 3");
  expect(stale).toContain("last successful result");
  expect(retry).not.toHaveBeenCalled();
});

test("unknown progress has no aria-valuenow and known progress is clamped", () => {
  for (const value of [null, NaN, Infinity]) {
    const html = render(<ui.ProgressBar aria-label="Sync" value={value} />);
    expect(html).toContain('role="progressbar"');
    expect(html).not.toContain("aria-valuenow");
  }
  expect(render(<ui.ProgressBar aria-label="Sync" value={8} max={0} />)).not.toContain("aria-valuenow");
  expect(render(<ui.ProgressBar aria-label="Sync" value={8} max={4} />)).toContain('aria-valuenow="4"');
  expect(render(<ui.ProgressBar aria-label="Sync" value={-1} />)).toContain('aria-valuenow="0"');
});

test("multi-select keeps chip actions outside the combobox and accepts empty string values", () => {
  const options = [{ value: "", label: "All" }, { value: "__flock_empty__", label: "Literal" }];
  const html = render(<MultiSelectDropdown values={[""]} options={options} onChange={vi.fn()} />);
  expect(html).toContain('role="combobox"');
  expect(html).toContain('aria-haspopup="listbox"');
  expect(html.indexOf('aria-label="Clear All"')).toBeGreaterThan(html.indexOf("</button>"));
  expect(render(<SelectDropdown value="__flock_empty__" options={options} onChange={vi.fn()} />))
    .toContain("Literal");
});

test("arrow navigation wraps without indexing an empty list", () => {
  expect(moveOption("ArrowDown", -1, 0)).toBe(-1);
  expect(moveOption("ArrowDown", -1, 3)).toBe(0);
  expect(moveOption("ArrowUp", 0, 3)).toBe(2);
  expect(moveOption("ArrowDown", 2, 3)).toBe(0);
  expect(moveOption("Home", 1, 3)).toBe(0);
  expect(moveOption("End", 1, 3)).toBe(2);
});

test("pane breakpoints use content width", () => {
  expect([759, 760, 1099, 1100].map(paneColumns)).toEqual([1, 2, 2, 3]);
});

test("tab, radio, status, table and escaped code semantics", () => {
  const items = [{ value: "one", label: "First", panel: "Panel" }];
  const html = render(
    <>
      <ui.Segmented aria-label="Layout" items={items} value="one" onValueChange={vi.fn()} />
      <ui.Tabs aria-label="Views" items={items} value="one" onValueChange={vi.fn()} />
      <ui.Badge tone="success">Connected</ui.Badge>
      <ui.PeerIdentity peerId="observer" detail="Local" />
      <ui.DataTable caption="Peers" columns={[{ id: "id", header: "ID", cell: row => row }]}
        rows={["hello"]} rowKey={row => row} />
      <ui.CodeBlock code="<script>example</script>" />
    </>
  );
  for (const role of ["radiogroup", "radio", "tablist", "tab", "tabpanel"]) {
    expect(html).toContain('role="' + role + '"');
  }
  expect(html).toContain("Connected");
  expect(html).toContain("observer");
  expect(html).toContain('scope="col"');
  expect(html).toContain("&lt;script&gt;");
  expect(html).not.toContain("<script>");
});
