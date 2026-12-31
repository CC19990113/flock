import { renderToStaticMarkup } from "react-dom/server";
import { expect, test, vi } from "vitest";
import { MigrationSection } from "../../../src/features/migration/MigrationSection";

vi.mock("../../../src/api", () => ({ isTauriEnv: () => false }));

test("settings entry offers an explicit migration launcher in both languages", () => {
  const english = renderToStaticMarkup(<MigrationSection locale="en" />);
  const chinese = renderToStaticMarkup(<MigrationSection locale="zh-CN" />);
  expect(english).toContain("Migrate preferences");
  expect(english).toMatch(/<button[^>]*>Open migration/);
  expect(chinese).toContain("打开迁移");
});
