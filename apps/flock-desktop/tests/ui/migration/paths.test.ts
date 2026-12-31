import { expect, test } from "vitest";
import { destinationKey } from "../../../src/features/migration/paths";

test("maps absolute workstation paths to the keys used by the rooms sidebar", () => {
  expect(destinationKey("/Projects/演示 App/")).toBe("/Projects/演示 App");
  expect(destinationKey("D:\\Projects\\Example")).toBe("d:/projects/example");
  expect(destinationKey("d:/projects/example/")).toBe("d:/projects/example");
});

test.each([
  "", "/", "C:\\", "~/relative", "relative", "a:folder", "file:///home/sample",
  "../other", "/a/../b", "D:\\a\\..\\b", "/a/./b", "/a//b", "/a/%2e%2e/b",
  "//share/dir", "\\\\server\\dir", "\\\\?\\C:\\dir", "/a\\b", "D:/aux.txt",
  "C:/dir:stream", "D:/con", "/a/\0b", "/a/b\n", "/a/\u202eb", "/a/b.", "/.hidden",
])("rejects unsafe or ambiguous destination (#%#)", value => {
  expect(destinationKey(value)).toBeNull();
});
