import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import { HarnessesView } from "../../../../src/components/HarnessesView";
import { UiTooltipProvider } from "../../../../src/components/ui";
import { HarnessesPage } from "../../../../src/features/harnesses";
import { harnessMessages } from "../../../../src/features/harnesses/messages";
import { getMessages } from "../../../../src/i18n";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { DesktopProvider, assertMessageParity, type LegacyPageProps } from "../../../../src/runtime";
import { harness, peer } from "../../shared/data";

const props: LegacyPageProps["harnesses"] = {
  online: true,
  harnesses: [
    { ...harness, supports_gui: true, supports_cli: true },
    { ...harness, id: "claude", name: "Claude", applied: false },
    { ...harness, id: "unknown", name: "Future" },
    { ...harness, id: "missing", name: "Missing", installed: false, applied: false },
  ],
  peers: [peer], onOpenWizard: vi.fn(), onSavePeer: vi.fn(),
};

function render(
  Page: typeof HarnessesView = HarnessesPage,
  input = props, uiStyle = "graphite", locale = "en", connected = true,
) {
  vi.stubGlobal("window", { localStorage: { getItem: () => JSON.stringify({ uiStyle, locale }) } });
  return renderToStaticMarkup(
    <PreferencesProvider>
      <UiTooltipProvider>
        <DesktopProvider value={{
          route: { tab: "harnesses" }, scopeId: 1, online: connected, sleeping: false, paused: false,
          navigate: vi.fn(), subscribeWs: vi.fn(),
        }}>
          <Page {...input} />
        </DesktopProvider>
      </UiTooltipProvider>
    </PreferencesProvider>,
  );
}

it("keeps both languages aligned and uses a single list with the same keys for all styles", () => {
  assertMessageParity(harnessMessages["zh-CN"], harnessMessages.en);
  for (const locale of ["zh-CN", "en"] as const) {
    const t = getMessages(locale);
    for (const style of ["graphite", "ledger", "instrument"]) {
      const html = render(HarnessesPage, props, style, locale);
      expect(html.match(/data-catalog="harness"/g)).toHaveLength(1);
      expect(html).toContain('data-layout="list"');
      expect(html.match(/type="search"/g)).toHaveLength(1);
      expect(Array.from(html.matchAll(/data-asset-key="([^"]+)"/g), found => found[1])).toEqual([
        "harness:chatgpt", "harness:claude", "harness:unknown", "harness:missing",
      ]);
      for (const text of [t.harnesses.doctor, t.harnesses.refresh, t.harnesses.previewDiffAll,
        t.harnesses.applyAll, t.harnesses.rollbackAll, t.settings.setupSourcesBtn, harnessMessages[locale].scope]) {
        expect(html).toContain(text.replaceAll("&", "&amp;"));
      }
    }
  }
});

it("the rollback entry still renders the legacy view and existing callbacks without any mount writes", () => {
  const html = render(HarnessesView);
  expect(html).not.toContain("data-catalog");
  expect(html).toContain("harness-matrix-graphite");
  expect(html).toContain('aria-label="Auto-Approve"');
  expect(html).toContain('aria-label="Dispatch Mode"');
  expect(html).toContain(harnessMessages.en.readOnly);
  expect(html).not.toContain('role="dialog"');
  expect(props.onOpenWizard).not.toHaveBeenCalled();
  expect(props.onSavePeer).not.toHaveBeenCalled();
});

it("uses the runtime connection as well as the route prop to lock writes without hiding the list", () => {
  for (const html of [
    render(HarnessesPage, props, "instrument", "en", false),
    render(HarnessesPage, { ...props, online: false }),
  ]) {
    expect(html).toContain(harnessMessages.en.offline);
    expect(html).toContain("harness:claude");
    const applyAll = html.match(/<button\b[^>]*>(?:(?!<\/button>)[\s\S])*?Apply All<\/button>/)?.[0];
    expect(applyAll).toContain('disabled=""');
  }
});

it("does not offer writes on a malformed snapshot or an unrecognized target", () => {
  const firstLoad = render(HarnessesPage, { ...props, harnesses: undefined });
  expect(firstLoad).toContain("Loading…");
  expect(firstLoad).not.toContain(getMessages("en").harnesses.emptyTitle);
  const html = render(HarnessesPage, { ...props, harnesses: [harness, harness] });
  expect(html).toContain(harnessMessages.en.invalid);
  expect(html).not.toContain("data-asset-key");
  const unknown = render(HarnessesView, { ...props, harnesses: [{ ...harness, id: "all" }] });
  expect(unknown).toContain(harnessMessages.en.readOnly);
  expect(unknown).not.toContain('role="switch"');
});
