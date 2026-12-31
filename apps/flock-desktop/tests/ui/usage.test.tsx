import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { UsageView, type UsageData } from "../../src/features/usage";
import { keyboardHost } from "./shared/keyboardHost";

const data: UsageData = {
  messages: [
    { id: "one", room_id: "a", from_peer: "alice", created_at: Date.UTC(2026, 11, 30),
      token_usage: { input_tokens: 40, output_tokens: 2, total_tokens: 42, cache_read_tokens: 0, cache_write_tokens: 0 } },
    { id: "two", room_id: "b", from_peer: "bob", created_at: Date.UTC(2026, 11, 31),
      token_usage: { input_tokens: 2, output_tokens: 3, total_tokens: 5, cache_read_tokens: 0, cache_write_tokens: 0, estimated: true } },
    { id: "three", room_id: "b", from_peer: "bob", created_at: 0 },
  ],
  worktrees: [{ id: "a", room_id: "a", repo_root: "/one" }, { id: "b", room_id: "b", repo_root: "/two" }],
  receipts: [{ room_id: "a", message_id: "one", receipt_id: "bill", model: "small" }],
};

it("renders a bilingual, project-scoped overview and reports absent charges as unknown", () => {
  const en = renderToStaticMarkup(<UsageView data={data} locale="en" repoRoot="/one" />);
  expect(en).toContain("Usage and cost");
  expect(en).toContain("42");
  expect(en).toContain("Measured");
  expect(en).toContain("Cost unknown");
  expect(en).not.toContain("/two");
  expect(en).not.toContain("bob");
  const zh = renderToStaticMarkup(<UsageView data={data} locale="zh-CN" />);
  for (const term of ["用量与成本", "47", "实测", "估算", "用量未知", "成本未知"]) {
    expect(zh).toContain(term);
  }
});

it("keeps microcharges visible and labels partial, estimated and cross-currency amounts", () => {
  const priced: UsageData = {
    ...data,
    receipts: [
      { room_id: "a", message_id: "one", receipt_id: "first",
        cost: { currency: "USD", micros: 1, estimated: false } },
      { room_id: "b", message_id: "two", receipt_id: "second",
        cost: { currency: "EUR", micros: 1_250_000, estimated: true } },
    ],
  };
  const html = renderToStaticMarkup(<UsageView data={priced} />);
  expect(html).toContain("USD 0.000001");
  expect(html).toContain("EUR 1.25");
  expect(html).toContain("Reported");
  expect(html).toContain("Estimated");
  expect(html).toContain("Unpriced entries · 1");
});

it("regroups an accessible table by project, model, agent and UTC day", async () => {
  const host = await keyboardHost();
  await host.render(<UsageView data={data} />);
  const keys = () => host.nodes("th").filter(node => node.getAttribute("scope") === "row")
    .map(node => node.textContent);
  expect(keys()).toEqual(["/one", "/two"]);
  expect(host.nodes("caption")[0].textContent).toContain("Project");
  await host.change("Group by", "model");
  expect(keys()).toEqual(["small", "Unknown"]);
  await host.change("Group by", "agent");
  expect(keys()).toEqual(["alice", "bob"]);
  await host.change("Group by", "day");
  expect(keys()).toEqual(["2026-12-30", "2026-12-31", "Unknown"]);
});

it("combines filters, distinguishes unknown values and resets without leaving the project scope", async () => {
  const host = await keyboardHost();
  await host.render(<UsageView data={data} />);
  const select = (label: string, value: string) => host.change(label,
    host.field(label).options.find(option => option.textContent === value)!.getAttribute("value")!);
  const count = () => host.nodes("dd")[0].textContent;
  await select("Project", "/two");
  expect(count()).toBe("5");
  await select("Model", "Unknown");
  await select("Agent", "bob");
  expect(count()).toBe("5");
  await select("Model", "small");
  expect(host.role("status")[0].textContent).toContain("No matching usage");
  await host.click("Reset filters");
  expect(count()).toBe("47");
  await host.render(<UsageView data={data} repoRoot="/one" />);
  expect(host.nodes("label").some(label => label.textContent === "Project")).toBe(false);
  await select("Model", "small");
  await host.click("Reset filters");
  expect(count()).toBe("42");
  expect(host.container.textContent).not.toContain("/two");
});

it("excludes undated usage on a date filter and announces reversed dates", async () => {
  const host = await keyboardHost();
  await host.render(<UsageView data={data} locale="zh-CN" />);
  await host.change("开始日期（UTC）", "2026-12-31");
  expect(host.nodes("dd")[0].textContent).toBe("5");
  expect(host.container.textContent).toContain("已排除日期未知的条目");
  await host.change("结束日期（UTC）", "2026-12-30");
  expect(host.role("alert")[0].textContent).toContain("日期范围无效");
  expect(host.field("结束日期（UTC）").getAttribute("aria-invalid")).toBe("true");
  await host.click("重置筛选");
  expect(host.nodes("dd")[0].textContent).toBe("47");
});

it("exposes deduplicated task and merged PR evidence and marks requested models", () => {
  const linked: UsageData = {
    ...data,
    messages: [{ ...data.messages![0], reply_to: "dispatch" }],
    goals: [{ goal: { id: "plan", room_id: "a" }, tasks: [
      { id: "finish", key: "release", goal_id: "plan", assignee_peer: "alice",
        status: "done", dispatch_message_id: "dispatch" },
    ] }],
    deliveries: [{ id: "delivery", room_id: "a", message_id: "dispatch", status: "delivered",
      model: "selected", target_peer: "alice" }],
    receipts: [{ room_id: "a", message_id: "one", receipt_id: "merged",
      pullRequests: [{ repo_root: "/one", number: 42, merged_at: Date.UTC(2026, 11, 31) }] }],
  };
  const html = renderToStaticMarkup(<UsageView data={linked} />);
  for (const term of ["Completed tasks · 1", "Merged PRs · 1", "release", "#42", "Requested model", "<summary"]) {
    expect(html).toContain(term);
  }
});

it("explains what a mixed snapshot cannot attribute to a date or a model", () => {
  const html = renderToStaticMarkup(<UsageView data={{
    summaries: [{ room_id: "a", message_count: 2, estimated_count: 1, total_tokens: 11, input_tokens: 2,
      output_tokens: 9, cache_read_tokens: 0, cache_write_tokens: 0, by_peer: {} }],
  }} />);
  expect(html).toContain("Mixed 11");
  expect(html).toContain("without a date or model");
  expect(html).toContain("cannot be split");
  expect(html).not.toContain("Measured 0");
});

it("identifies the unconfirmed model in its own group alongside reported models", async () => {
  const host = await keyboardHost();
  await host.render(<UsageView data={{
    ...data,
    messages: [data.messages![0], { ...data.messages![1], reply_to: "dispatch" }],
    deliveries: [{ id: "delivery", room_id: "b", message_id: "dispatch", status: "delivered",
      model: "selected", target_peer: "bob" }],
  }} />);
  await host.change("Group by", "model");
  const rows = host.nodes("tr");
  expect(rows.find(row => row.textContent.includes("selected"))!.textContent).toContain("Requested model");
  expect(rows.find(row => row.textContent.includes("small"))!.textContent).not.toContain("Requested model");
});
