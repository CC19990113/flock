import { expect, test } from "vitest";
import { exportMigration, parseMigration, readPackageFile } from "../../../src/features/migration/portable";

const source = {
  theme: "dark", locale: "zh-CN", density: "compact", motion: "reduce",
  fontFamily: "serif", monoFamily: "menlo", fontSize: "lg",
} as const;

test("v1 round trips only the seven supported settings and anonymous workspace count", () => {
  const local = { ...source, uiStyle: "ledger", notes: "omit", directory: "/sample/project" } as const;
  const text = exportMigration(local, 2);
  const expected = { format: "flock.desktop", version: 1, preferences: source, collapsedWorkspaces: 2 };
  expect(JSON.parse(text)).toEqual(expected);
  expect(parseMigration(text)).toEqual(expected);
});

const valid = { format: "flock.desktop", version: 1, preferences: source, collapsedWorkspaces: 0 };

test.each([
  "{", "null", "[]", JSON.stringify(valid).padEnd(9000),
  ...[
    { version: 2 }, { format: "other" }, { paths: ["../outside"] }, { preferences: null },
    { collapsedWorkspaces: 51 }, { collapsedWorkspaces: -1 }, { collapsedWorkspaces: 1.2 },
    { collapsedWorkspaces: ["/remote"] }, { preferences: { ...source, extra: true } },
    { preferences: { ...source, locale: undefined } }, { preferences: { ...source, fontSize: ["lg"] } },
    { preferences: { ...source, theme: "custom" } }, { preferences: { ...source, ["__proto__"]: {} } },
  ].map(change => JSON.stringify({ ...valid, ...change })),
])("rejects a bad envelope, version, size or field without echoing input (#%#)", text => {
  expect(() => parseMigration(text)).toThrow(/^invalid$/);
});

test("export also refuses invalid local preference values", () => {
  const local = { ...source, uiStyle: "graphite" } as const;
  expect(() => exportMigration(Object.assign({}, local, { theme: "other" }), 0)).toThrow(/^invalid$/);
});

test("accepts a local UTF-8 file and rejects oversized files before reading their contents", async () => {
  const file = new Blob([JSON.stringify(valid)]);
  await expect(readPackageFile(file)).resolves.toEqual(valid);
  const oversized = { size: 9000, arrayBuffer: () => { throw new Error("read"); } };
  await expect(readPackageFile(oversized)).rejects.toThrow(/^invalid$/);
  await expect(readPackageFile(new Blob([new Uint8Array([255])]))).rejects.toThrow(/^invalid$/);
});
