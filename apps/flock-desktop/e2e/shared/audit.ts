import AxeBuilder from "@axe-core/playwright";
import type { Locator, Page } from "@playwright/test";
import { getMessages } from "../../src/i18n";
import { goal } from "../../tests/ui/shared/data";
import type { Tab } from "../../tests/ui/shared/scenarios";

// Legacy page selectors are isolated here so 08c can target new and old entries separately.
export function primary(page: Page, tab: Tab, locale: "en" | "zh-CN"): Locator {
  const main = page.getByRole("main");
  const t = getMessages(locale);
  switch (tab) {
    case "rooms": return main.locator(".room-list-item").first();
    case "goals": return main.getByRole("button").filter({ hasText: goal.goal.title });
    case "sessiongraph": return main.getByPlaceholder(t.sessiongraph.searchPlaceholder);
    case "roster": return main.getByRole("tab").first();
    case "federation": return main.getByRole("tab", { name: t.federation.tabAdvanced });
    case "harnesses": return main.getByRole("button", { name: t.harnesses.previewDiffAll });
    case "mcp": return main.getByRole("button", { name: t.mcp.addMcp, exact: true });
    case "skills": return main.getByRole("button", { name: t.skills.newSkill, exact: true });
    case "logs": return main.locator(".logs-search-input");
    case "settings": return main.getByRole("button", { name: t.settings.update.checkBtn });
  }
}

export async function inspectPage(page: Page, action: Locator) {
  const findings: string[] = [];
  const layout = await page.evaluate(() => {
    const root = document.documentElement;
    const labels = Array.from(document.querySelectorAll("[placeholder],[aria-label],[title]"))
      .flatMap(el => ["placeholder", "aria-label", "title"].map(name => el.getAttribute(name)));
    return {
      overflow: Math.max(root.scrollWidth, document.body.scrollWidth) - root.clientWidth,
      placeholders: [document.body.innerText, ...labels].join("\n").match(/\{\w+\}/g) ?? [],
    };
  });
  if (layout.overflow > 1) findings.push("horizontal-overflow:" + layout.overflow);
  if (layout.placeholders.length) findings.push("placeholders:" + layout.placeholders.join(","));

  if (await action.count() !== 1 || !await action.isVisible() || !await action.isEnabled()) {
    findings.push("action-unavailable");
  } else {
    // Check the actual hit target without issuing a user action or mutating backend data.
    await action.scrollIntoViewIfNeeded();
    const clipped = await action.evaluate(el => {
      const r = el.getBoundingClientRect();
      const hit = (x: number, y: number) => el.contains(document.elementFromPoint(x, y));
      const y = r.top + r.height / 2;
      return r.width < 1 || r.height < 1 || !hit(r.left + 2, y) ||
        !hit(r.right - 2, y) || !hit(r.left + r.width / 2, y) ||
        (el.tagName !== "INPUT" && el.scrollWidth > el.clientWidth + 1);
    });
    if (clipped) findings.push("action-clipped");
  }

  const results = await new AxeBuilder({ page }).analyze();
  for (const rule of results.violations) {
    for (const node of rule.nodes) {
      const impact = node.impact ?? rule.impact;
      if (impact === "critical" || impact === "serious") {
        findings.push([impact, rule.id, ...node.target].join(":"));
      }
    }
  }
  return findings;
}
