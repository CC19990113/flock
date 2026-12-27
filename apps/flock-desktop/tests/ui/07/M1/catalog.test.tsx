import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import { McpHubView } from "../../../../src/components/McpHubView";
import { UiTooltipProvider } from "../../../../src/components/ui";
import { selectAssetRows } from "../../../../src/features/assets/catalog/view";
import { McpPage } from "../../../../src/features/mcp";
import { McpCatalog } from "../../../../src/features/mcp/McpPage";
import { mcpMessages } from "../../../../src/features/mcp/messages";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { assertMessageParity, type LegacyPageProps } from "../../../../src/runtime";
import { overview } from "./cases";

it("keeps the legacy page distinct and exports the same props for 02c", () => {
  const props: LegacyPageProps["mcp"] = { online: true, harnesses: [], peerAvatars: {} };
  expect((<McpPage {...props} />).type).toBe(McpPage);
  expect(McpPage).not.toBe(McpHubView);
  assertMessageParity(mcpMessages["zh-CN"], mcpMessages.en);
});

it.each(["graphite", "ledger", "instrument"])("uses the shared catalog and filter in %s", uiStyle => {
  const snapshot = { kind: "mcp" as const, overview };
  const controls = {
    snapshot, busy: false, disabled: false, refreshing: false, refresh: vi.fn(), edit: vi.fn(),
    remove: vi.fn(), togglePeer: vi.fn(), keepAlive: vi.fn(), inspect: vi.fn(), adopt: vi.fn(), sources: vi.fn(),
  };
  for (const locale of ["en", "zh-CN"]) {
    vi.stubGlobal("window", { localStorage: { getItem: () => JSON.stringify({ locale, uiStyle }) } });
    const html = renderToStaticMarkup(
      <PreferencesProvider><UiTooltipProvider><McpCatalog controls={controls} /></UiTooltipProvider></PreferencesProvider>,
    );
    expect(html).toContain('data-catalog="mcp"');
    expect(html).toContain('data-layout="list"');
    expect(html).toContain(locale === "en" ? "Search assets" : "搜索资产");
    expect(html).toContain(locale === "en" ? "Add MCP" : "添加 MCP");
    expect(Array.from(html.matchAll(/data-asset-key="([^"]+)"/g), match => match[1]))
      .toEqual(selectAssetRows(snapshot).map(row => row.key));
    expect(html).not.toContain("demo.js");
  }
});
