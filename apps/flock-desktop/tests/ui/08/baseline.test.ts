import { describe, expect, test } from "vitest";
import { getMessages } from "../../../src/i18n";
import { commandPage } from "../shared/data";
import { scenarios, tabs } from "../shared/scenarios";

describe("08a fixture invariants", () => {
  test("each of the 264 page scenarios has a unique name", () => {
    const cases = scenarios.flatMap(({ id }) => tabs.map(tab => id + "/" + tab));
    expect(cases).toHaveLength(264);
    expect(new Set(cases).size).toBe(264);
    for (const locale of ["zh-CN", "en"] as const) {
      expect(Object.keys(getMessages(locale).app.tabs).sort()).toEqual([...tabs, "webhooks"].sort());
    }
  });

  test("600 logs in three pages have no gaps or repeated cursor items", () => {
    const params = new URLSearchParams("limit=200");
    const ids: number[] = [];
    for (let i = 0; i < 3; i++) {
      const result = commandPage(params, 600);
      expect(result.has_more).toBe(i < 2);
      ids.push(...result.entries.map(e => e.seq));
      params.set("before_seq", String(ids.at(-1)));
    }
    expect(ids).toEqual(Array.from({ length: 600 }, (_, i) => 600 - i));
    expect(commandPage(params, 600).entries).toEqual([]);
  });

  test("a search with no hits preserves the dataset count", () => {
    expect(commandPage(new URLSearchParams("query=missing"), 1000))
      .toMatchObject({ total_count: 1000, filtered_count: 0, has_more: false, entries: [] });
  });
});
