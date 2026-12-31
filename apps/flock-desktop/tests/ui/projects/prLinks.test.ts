import { expect, it } from "vitest";
import { parsePullInput } from "../../../src/features/github/intake";

it.each(["commits", "checks", "files", "changes"])(
  "opens the same pull request from the %s tab",
  tab => {
    const url = `https://github.com/team/project/pull/62/${tab}?view=split#section`;
    expect(parsePullInput(url)).toEqual({ repo: "team/project", number: 62 });
  },
);

it.each(["0", "01", "2147483648"])("rejects invalid PR number %s in a link", number => {
  expect(parsePullInput(`https://github.com/team/project/pull/${number}`)).toBeNull();
});
