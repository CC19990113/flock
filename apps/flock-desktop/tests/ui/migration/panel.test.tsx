import { MigrationPanel } from "../../../src/features/migration/MigrationPanel";
import { Review } from "../../../src/features/migration/Review";
import { exportMigration, parseMigration } from "../../../src/features/migration/portable";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, test, vi } from "vitest";
import { DEFAULT_PREFERENCES } from "../../../src/preferences";
import { COLLAPSED_GROUPS_STORAGE_KEY } from "../../../src/features/rooms/sidebar/model";
import { readLocal } from "../../../src/features/migration/restore";
import { ExportPanel } from "../../../src/features/migration/ExportPanel";

vi.mock("../../../src/api", () => ({ isTauriEnv: () => false }));

const local = readLocal({
  getItem: key => key === COLLAPSED_GROUPS_STORAGE_KEY ? '["/example"]' : JSON.stringify(DEFAULT_PREFERENCES),
  setItem: () => { throw new Error("unexpected write"); },
  removeItem: () => { throw new Error("unexpected removal"); },
});

test.each(["en", "zh-CN"] as const)("export preview in %s starts without paths and offers a text fallback", locale => {
  const html = renderToStaticMarkup(<ExportPanel local={local} locale={locale} />);
  expect(html).toContain(locale === "en" ? "Download JSON" : "下载 JSON");
  expect(html).toContain(locale === "en" ? "Theme" : "主题");
  expect(html).toContain("/example");
  const payload = html.match(/<textarea[^>]*>(.*?)<\/textarea>/s)?.[1].replaceAll("&quot;", '"') ?? "";
  expect(payload).not.toContain("/example");
  expect(JSON.parse(payload).collapsedWorkspaces).toBe(0);
});

test.each(["en", "zh-CN"] as const)("review in %s shows differences, skips mapping and disables empty apply", locale => {
  const incoming = parseMigration(exportMigration({ ...local.preferences, theme: "light" }, 1));
  const html = renderToStaticMarkup(
    <Review local={local} locale={locale} incoming={incoming} onBack={vi.fn()} onApply={vi.fn()} />
  );
  expect(html).toContain(locale === "en" ? "Light" : "浅色");
  expect(html).toContain(locale === "en" ? "Map workspace #1" : "映射工作区 #1");
  expect(html).not.toContain('checked=""');
  expect(html).toMatch(/<button[^>]+disabled=""[^>]*>[^<]*(Apply and reload|应用并重新加载)/);
});

test.each(["en", "zh-CN"] as const)("migration panel in %s limits scope and offers validated import", locale => {
  const html = renderToStaticMarkup(<MigrationPanel local={local} locale={locale} onClose={vi.fn()} />);
  expect(html).toContain(locale === "en" ? "Reauthorize" : "重新授权");
  expect(html).toContain(locale === "en" ? "workflows" : "工作流");
  expect(html).toContain(locale === "en" ? "Export" : "导出");
  expect(html).toContain('type="file"');
  expect(html).toContain(locale === "en" ? "Preview JSON" : "预览 JSON");
  expect(html).not.toContain("/example");
});
