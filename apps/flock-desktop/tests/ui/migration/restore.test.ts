import { expect, test, vi } from "vitest";
import { DEFAULT_PREFERENCES, PREFERENCES_STORAGE_KEY as prefs } from "../../../src/preferences";
import { ARCHIVED_GROUP_KEY, COLLAPSED_GROUPS_STORAGE_KEY as groups } from "../../../src/features/rooms/sidebar/model";
import { exportMigration, parseMigration } from "../../../src/features/migration/portable";
import { applyMigration, preview, readLocal } from "../../../src/features/migration/restore";

vi.mock("../../../src/api", () => ({ isTauriEnv: () => false }));

function memory(values: Record<string, string> = {}) {
  const data = new Map(Object.entries(values));
  return {
    data,
    getItem: vi.fn((key: string) => data.get(key) ?? null),
    setItem: vi.fn((key: string, value: string) => { data.set(key, value); }),
    removeItem: vi.fn((key: string) => { data.delete(key); }),
  };
}

const desktop = { ...DEFAULT_PREFERENCES, theme: "dark", locale: "zh-CN" } as const;

test("preview reads only the two owned entries and offers only valid collapsed paths", () => {
  const storage = memory({
    [prefs]: JSON.stringify(desktop),
    [groups]: JSON.stringify(["", ARCHIVED_GROUP_KEY, "/sample/work", "../invalid", "/sample/work/"]),
    unrelated: "unrelated",
  });
  const local = readLocal(storage);
  expect(local.preferences).toEqual(desktop);
  expect(local.workspaces).toEqual(["/sample/work"]);
  expect(storage.getItem.mock.calls).toEqual([[prefs], [groups]]);
  expect(storage.setItem).not.toHaveBeenCalled();
  expect(parseMigration(exportMigration(local.preferences, local.workspaces.length)).collapsedWorkspaces).toBe(1);
  expect(readLocal(memory()).preferences).toEqual(DEFAULT_PREFERENCES);
  expect(() => readLocal(memory({ [prefs]: "{" }))).toThrow(/^storage$/);
  expect(() => readLocal(memory({ [groups]: "{}" }))).toThrow(/^storage$/);
});

const incoming = parseMigration(exportMigration(desktop, 3));

test("preview keeps local conflicts until selected and counts only new mapped groups", () => {
  const storage = memory({ [groups]: JSON.stringify(["/sample/work"]) });
  const local = readLocal(storage);
  const skipped = preview(local, incoming, { replace: [], paths: [null, null, null] });
  expect(skipped.conflicts).toEqual(["theme", "locale"]);
  expect(skipped.patch).toEqual({});
  expect(skipped.additions).toEqual([]);
  const choices = { replace: ["theme"] as const, paths: ["/sample/work", "D:\\Demo", null] };
  const plan = preview(local, incoming, choices);
  expect(plan.patch).toEqual({ theme: "dark" });
  expect(plan.additions).toEqual(["d:/demo"]);
  expect(plan.mappings).toEqual(["existing", "add", "skip"]);
  expect(storage.setItem).not.toHaveBeenCalled();
  expect(local.preferences.theme).toBe(DEFAULT_PREFERENCES.theme);
});

test("preview blocks duplicate targets, invalid paths and incomplete decisions", () => {
  const local = readLocal(memory());
  const choices = { replace: [], paths: ["D:/Demo", "d:\\demo", "../dir"] };
  expect(preview(local, incoming, choices).mappings).toEqual(["duplicate", "duplicate", "invalid"]);
  expect(() => preview(local, incoming, { replace: [], paths: [] })).toThrow(/^invalid$/);
});

const decisions = { replace: ["theme"] as const, paths: ["/new/project", null, null] };

test("round trip applies just selected settings and mapped groups, without touching unrelated data", () => {
  const original = readLocal(memory({ [prefs]: JSON.stringify(desktop), [groups]: '["/source"]' }));
  const pkg = parseMigration(exportMigration(original.preferences, original.workspaces.length));
  const target = memory({ [prefs]: '{"locale":"en","uiStyle":"ledger"}', unrelated: "untouched" });
  const choices = { ...decisions, paths: ["/new/project"] };
  applyMigration(target, readLocal(target), pkg, choices);
  const result = readLocal(target);
  expect(result.preferences).toEqual({ ...DEFAULT_PREFERENCES, theme: "dark", locale: "en", uiStyle: "ledger" });
  expect(result.collapsed).toEqual([ARCHIVED_GROUP_KEY, "/new/project"]);
  expect(target.data.get("unrelated")).toBe("untouched");
  expect(target.setItem).toHaveBeenCalledTimes(2);
  applyMigration(target, result, pkg, choices);
  expect(target.setItem).toHaveBeenCalledTimes(2);
});

test("apply checks the package and mappings again before writing", () => {
  const target = memory();
  const snapshot = readLocal(target);
  const changed = Object.assign({}, incoming, { version: 2 });
  expect(() => applyMigration(target, snapshot, changed, decisions)).toThrow(/^invalid$/);
  for (const paths of [["../outside", null, null], ["/a", "/a", null]]) {
    expect(() => applyMigration(target, snapshot, incoming, { ...decisions, paths })).toThrow(/^invalid$/);
  }
  expect(target.setItem).not.toHaveBeenCalled();
});

test.each([prefs, groups])("rejects stale preview after concurrent changes (#%#)", key => {
  const target = memory();
  const snapshot = readLocal(target);
  target.data.set(key, key === prefs ? '{"locale":"en"}' : '["/other"]');
  expect(() => applyMigration(target, snapshot, incoming, decisions)).toThrow(/^stale$/);
  expect(target.setItem).not.toHaveBeenCalled();
});

test.each(["throw", "silent", "after-write"])("restores exact or missing entries on second write failure (%s)", mode => {
  for (const existing of [true, false]) {
    const before: Record<string, string> = existing ? { [prefs]: '{ "theme": "light" }', [groups]: '["/before"]' } : {};
    const target = memory({ ...before, unrelated: "keep" });
    const saved = new Map(target.data);
    const initial = readLocal(target);
    target.setItem.mockImplementationOnce((key, value) => { target.data.set(key, value); })
      .mockImplementationOnce((key, value) => {
        if (mode === "silent") return;
        if (mode === "after-write") target.data.set(key, value);
        throw new Error("write");
      });
    expect(() => applyMigration(target, initial, incoming, decisions)).toThrow(/^restored$/);
    expect(target.data).toEqual(saved);
  }
});

test("reports incomplete rollback separately when storage refuses a restore", () => {
  const target = memory();
  target.setItem.mockImplementationOnce((key, value) => { target.data.set(key, value); })
    .mockImplementationOnce(() => { throw new Error("write"); });
  target.removeItem.mockImplementation(() => { throw new Error("remove"); });
  expect(() => applyMigration(target, readLocal(target), incoming, decisions)).toThrow(/^incomplete$/);
});

test("a concurrent edit during the second write is detected and never undone", () => {
  const target = memory({ [groups]: '["/before"]' });
  const concurrent = '{"theme":"light"}';
  target.setItem.mockImplementation((key, value) => {
    target.data.set(key, value);
    if (key === groups) target.data.set(prefs, concurrent);
  });
  expect(() => applyMigration(target, readLocal(target), incoming, decisions)).toThrow(/^incomplete$/);
  expect(target.data.get(prefs)).toBe(concurrent);
  expect(target.data.get(groups)).toBe('["/before"]');
});
