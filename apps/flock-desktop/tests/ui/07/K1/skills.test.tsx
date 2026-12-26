import type { ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import { SkillsView } from "../../../../src/components/SkillsView";
import { UiTooltipProvider, type DialogProps } from "../../../../src/components/ui";
import { selectAssetRows } from "../../../../src/features/assets/catalog/view";
import { SkillsPage } from "../../../../src/features/skills";
import { SkillCatalog } from "../../../../src/features/skills/SkillsPage";
import { SkillForm } from "../../../../src/features/skills/SkillForm";
import { adoptSkill, editSkill, type FormDraft } from "../../../../src/features/skills/model/changes";
import { getMessages } from "../../../../src/i18n";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { DesktopProvider, type Desktop } from "../../../../src/runtime";
import { group, overview, skill } from "./cases";

// Radix portals are tested in the isolated 08 browser build.
vi.mock("../../../../src/components/ui", async importOriginal => ({
  ...await importOriginal<typeof import("../../../../src/components/ui")>(),
  Dialog: ({ title, children, footer }: DialogProps) => <section>{title}{children}{footer}</section>,
}));

function render(children: ReactNode, uiStyle = "graphite", locale = "en") {
  vi.stubGlobal("window", { localStorage: { getItem: () => JSON.stringify({ locale, uiStyle }) } });
  const desktop: Desktop = {
    scopeId: 0, online: true, paused: false, sleeping: false, route: { tab: "skills" },
    navigate: vi.fn(), subscribeWs: () => () => {},
  };
  return renderToStaticMarkup(
    <DesktopProvider value={desktop}>
      <PreferencesProvider><UiTooltipProvider>{children}</UiTooltipProvider></PreferencesProvider>
    </DesktopProvider>
  );
}

it("keeps the public entry and separately selectable legacy entry safe before the first scan", () => {
  expect(SkillsPage).not.toBe(SkillsView);
  for (const Page of [SkillsPage, SkillsView]) {
    const online = render(<Page online />);
    expect(online).toContain("New Skill");
    expect(online).toContain("Global Rollback");
    expect(online).not.toContain("No managed skills yet");
    expect(online.match(/<button[^>]*disabled=""/g)).toHaveLength(5);
    expect(render(<Page online={false} />)).toContain(getMessages("en").app.daemonOffline);
  }
});

it.each(["graphite", "ledger", "instrument"])("renders A2 default list, filter counts and row keys for %s", style => {
  const html = render(<SkillCatalog overview={overview} busy={false} disabled={false} open={vi.fn()} />, style);
  expect(html).toContain('data-layout="list"');
  expect(html).toContain('aria-label="Search assets"');
  expect(html).toContain("Unmanaged (1)");
  expect(html).toContain("Conflict (1)");
  expect(Array.from(html.matchAll(/data-asset-key="([^"]+)"/g), match => match[1]))
    .toEqual(selectAssetRows({ kind: "skill", overview }).map(row => row.key));
});

it.each(["en", "zh-CN"] as const)("renders the draft editor, import and source controls in %s", locale => {
  const s = getMessages(locale).skills;
  const form = (draft: FormDraft) => render(
    <SkillForm draft={draft} online writing={false} blocked={null} change={vi.fn()} close={vi.fn()} submit={vi.fn()} />,
    "ledger", locale,
  );
  expect(form(editSkill())).toContain(s.skillMdLabel);
  expect(form(editSkill(skill))).toContain(s.loadingContent);
  expect(form({ kind: "import", id: "", path: "/mock/demo.zip", peers: [] })).toContain(s.importPathHint);
  const adopt = form(adoptSkill(group));
  expect(adopt).toContain(s.adoptSourceLabel);
  expect(adopt).toContain(s.adoptPreviewBtn);
  expect(adopt).toContain("Two distinct versions");
  expect(adopt).toContain("/mock/remote");
  expect(adopt).toContain('value="custom:Atlas"');
  expect(adopt.match(/<input(?=[^>]*type="checkbox")(?=[^>]*disabled="")[^>]*>/g)).toHaveLength(2);
});
