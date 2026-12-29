import type { ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import * as legacy from "../../../../src/components/AssetMatrixShared";
import { UiTooltipProvider } from "../../../../src/components/ui";
import * as catalog from "../../../../src/features/assets/catalog/view";
import { catalogMessages } from "../../../../src/features/assets/catalog/view/messages";
import { getMessages } from "../../../../src/i18n";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { assertMessageParity } from "../../../../src/runtime";
import { harnesses, mcp, skills } from "./cases";

const t = getMessages("en");

function render(children: ReactNode, locale = "en", uiStyle = "graphite") {
  vi.stubGlobal("window", { localStorage: { getItem: () => JSON.stringify({ locale, uiStyle }) } });
  return renderToStaticMarkup(
    <PreferencesProvider><UiTooltipProvider>{children}</UiTooltipProvider></PreferencesProvider>,
  );
}

it("keeps legacy components and helpers identical to the public view exports", () => {
  for (const key of [
    "AssetMutationPreviewBody", "PeerToggleMatrix", "ExternalSourcesModal",
    "formatSourceHarnessLabel", "inferPeersFromHarnesses", "isExternalSourceHarness",
    "toAssetPeerId", "togglePeerInList",
  ] as const) {
    expect(catalog[key]).toBeDefined();
    expect(legacy[key]).toBe(catalog[key]);
  }
  assertMessageParity(catalogMessages["zh-CN"], catalogMessages.en);
});

it("renders one toolbar and the same stable rows for every style", () => {
  const snapshot = { kind: "mcp", overview: mcp } as const;
  const keys = catalog.selectAssetRows(snapshot).map(row => row.key);
  for (const style of ["graphite", "instrument", "ledger"]) {
    const html = render(<catalog.AssetList snapshot={snapshot} toolbar={<button>New</button>} />, "en", style);
    expect(html.match(/role="toolbar"/g)).toHaveLength(1);
    expect(html).toContain('aria-label="Search assets"');
    expect(html).toContain('aria-label="Status"');
    expect(html).toContain("Unmanaged (2)");
    expect(html).toContain("Conflict (1)");
    expect(html).toContain("New");
    expect(html).toContain('data-layout="list"');
    expect(Array.from(html.matchAll(/data-asset-key="([^"]+)"/g), match => match[1])).toEqual(keys);
    expect(html.match(/aria-current="true"/g)).toHaveLength(1);
  }
});

it("localizes the filter and layout controls independently of the selected style", () => {
  const html = render(
    <catalog.AssetFilterBar snapshot={{ kind: "harness", harnesses }}
      filter={{ query: "runner", status: "applied", detectedOnly: true }}
      layout="cards" onLayoutChange={vi.fn()} onFilterChange={vi.fn()} busy />,
    "zh-CN", "ledger",
  );
  for (const label of ["搜索资产", "已安装 (3)", "运行中 (2)", "已接入 (2)", "列表", "卡片"]) {
    expect(html).toContain(label);
  }
  expect(html).toContain('value="runner"');
  expect(html.match(/aria-checked="true"/g)).toHaveLength(2);
  expect(html.match(/<button[^>]*disabled=""/g)).toHaveLength(6);
  expect(html).toMatch(/<input[^>]*type="search"[^>]*disabled=""/);
  expect(html).toMatch(/<input[^>]*type="checkbox"[^>]*disabled=""/);
});

it("supports an empty catalog without mounting a stale inspector", () => {
  const detail = vi.fn();
  const html = render(<catalog.AssetList snapshot={{ kind: "skill", overview: { managed: [], discovered: [] } }}
    empty="Nothing installed" renderDetail={detail} />);
  expect(html).toContain("Nothing installed");
  expect(html).not.toContain("data-asset-key");
  expect(detail).not.toHaveBeenCalled();
});

it("exposes full matching source groups and a separate slot for page actions", () => {
  const [server] = catalog.selectAssetRows({ kind: "mcp", overview: mcp }, { query: "custom:地图源" });
  const [skill] = catalog.selectAssetRows({ kind: "skill", overview: skills }, { query: "custom:团队" });
  const html = render(
    <>
      <catalog.AssetDetail row={server}><button>Review</button></catalog.AssetDetail>
      <catalog.AssetDetail row={skill} />
    </>,
  );
  for (const text of ["Review", "Conflict", "Claude Desktop", "地图源", "External Library", "团队",
    "Read-only source", "/desktop/config.json", "/project/config.json", "/work/map", "/shared/map"]) {
    expect(html).toContain(text);
  }
  expect(html).not.toContain("hidden-value");
});

it("keeps running, applied, installed and cached indications distinct", () => {
  const [configured] = catalog.selectAssetRows({ kind: "harness", harnesses }, { query: "configured" });
  const [cached] = catalog.selectAssetRows({ kind: "mcp", overview: mcp }, { query: "cached" });
  const html = render(<catalog.AssetDetail row={configured} />);
  for (const text of ["Not Detected", "Not running", "Applied"]) expect(html).toContain(text);
  const server = render(<catalog.AssetDetail row={cached} />);
  expect(server).toContain("Cached");
  expect(server).not.toContain("Running");
  expect(server).not.toContain("hidden-value");
});

it("never maps external sources containing known peer names to distribution targets", () => {
  expect(legacy.toAssetPeerId("external:cursor")).toBeNull();
  expect(legacy.toAssetPeerId("custom:claude-tools")).toBeNull();
  expect(legacy.formatSourceHarnessLabel(t, "external:codex-plugin")).toBe("external:codex-plugin");
  expect(legacy.inferPeersFromHarnesses(["external:cursor", "custom:claude", "dsh_desktop", "dsh"])).toEqual(["dsh"]);
  expect(legacy.togglePeerInList(["dsh", "future-peer"], "chatgpt")).toEqual(["dsh", "chatgpt", "future-peer"]);
  expect(legacy.togglePeerInList(["dsh", "future-peer"], "dsh")).toEqual(["future-peer"]);
});

it("preserves independent matrix controls, advisories and disabled state", () => {
  const toggle = vi.fn();
  const html = render(<legacy.PeerToggleMatrix t={t} enabledPeers={["dsh", "claude"]}
    onToggle={toggle} compact disabled advisories={{ claude: "Restart required" }} />);
  expect(html.match(/aria-pressed="true"/g)).toHaveLength(2);
  expect(html).toContain("Restart required");
  expect(html.match(/disabled=""/g)).toHaveLength(10);
  expect(toggle).not.toHaveBeenCalled();
  expect(legacy.toAssetPeerId("pi")).toBe("pi");
  const piSelected = legacy.togglePeerInList([], "pi");
  expect(piSelected).toEqual(["pi"]);
  expect(legacy.togglePeerInList(piSelected, "pi")).toEqual([]);
});

it("renders escaped file previews, action summaries, and the no-op result", () => {
  const props = { t, actionsHeading: "Changes", emptyMessage: "No writes" };
  const result = { message: "Review changes", dry_run: true, actions: [{
    action: "update", harness: "external:cursor", path: "/demo/map",
    summary: "Replace entry", diff_preview: "+ <script>demo</script>",
  }] };
  const html = render(<legacy.AssetMutationPreviewBody {...props} result={result} />);
  for (const text of ["Changes", "Review changes", "Cursor", "Replace entry", "/demo/map", "&lt;script&gt;"]) {
    expect(html).toContain(text);
  }
  expect(html).not.toContain("<script>");
  const empty = render(<legacy.AssetMutationPreviewBody {...props} result={{ ...result, actions: [] }} />);
  expect(empty).toContain("No writes");
  expect(empty).not.toContain("/demo/map");
});
