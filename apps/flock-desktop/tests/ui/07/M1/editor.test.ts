import { expect, it } from "vitest";
import {
  buildInitialForm, formToPayload, parseRawMcpJson, validationError,
} from "../../../../src/features/mcp/model/editor";
import { summarizeTransport, validateOverview } from "../../../../src/features/mcp/model/overview";
import { group, overview, server } from "./cases";

it("round trips command, cwd, arguments, masked values, peers and timeouts", () => {
  const input = {
    ...server.server, description: null, enabled_peers: ["claude", "future"],
    transport: { type: "stdio" as const, command: "node", args: ["demo.js", "a b"],
      env: { TEST: "••••••••" }, cwd: "/mock" },
    idle_timeout_secs: 120, call_timeout_secs: 15, keep_alive: true,
  };
  const form = buildInitialForm(input);
  const json = formToPayload(form);
  expect(json).toMatchObject({ id: input.id, transport: input.transport, enabled_peers: input.enabled_peers,
    keep_alive: true, description: null, idle_timeout_secs: 120, call_timeout_secs: 15 });
  expect(parseRawMcpJson(JSON.stringify(json), form)).toEqual(json);
  expect(validationError(json)).toBeNull();
  expect(summarizeTransport(json.transport)).toBe("node demo.js a b");
});

it.each(["sse", "http"] as const)("keeps %s headers in the editor only and strips URL queries in summaries", type => {
  const transport = { type, url: "https://mock.test/api?key=demo", headers: { "X-Demo": "demo" } };
  const payload = parseRawMcpJson(JSON.stringify({ mcpServers: { foo: transport } }), buildInitialForm());
  expect(payload.id).toBe("foo");
  expect(formToPayload(buildInitialForm(payload))).toEqual(payload);
  expect(summarizeTransport(payload.transport)).toBe("https://mock.test/api");
  expect(validationError(payload)).toBeNull();
});

it("keeps the original ID on edit, including nested JSON and transport fragments", () => {
  const form = buildInitialForm(server.server);
  for (const config of [
    { id: "other", url: "https://mock.test" },
    { mcpServers: { other: { url: "https://mock.test" } } },
    { id: "other", transport: { type: "http", url: "https://mock.test" } },
  ]) {
    expect(parseRawMcpJson(JSON.stringify(config), form, server.server.id)).toMatchObject({
      id: server.server.id, enabled_peers: server.server.enabled_peers,
      transport: { type: "http", url: "https://mock.test" },
    });
  }
});

it("rejects invalid JSON and ambiguous imports without mutating the form", () => {
  const form = buildInitialForm(server.server);
  for (const text of ["{", "null", "[]", '{"mcpServers":{}}', '{"mcpServers":{"a":{},"b":{}}}',
    '{"transport":{"type":"other"}}', '{"command":"demo","env":[]}']) {
    expect(() => parseRawMcpJson(text, form)).toThrow();
  }
  expect(form).toEqual(buildInitialForm(server.server));
});

it("validates both editor modes before a review", () => {
  const empty = buildInitialForm();
  expect(validationError(formToPayload(empty))).toBe("validationIdRequired");
  expect(validationError(formToPayload({ ...empty, id: "foo" }))).toBe("validationCommandRequired");
  expect(validationError(parseRawMcpJson('{"id":"foo","type":"sse","url":" "}', empty))).toBe("validationUrlRequired");
  expect(validationError(parseRawMcpJson('{"id":"foo","command":"demo","call_timeout_secs":1}', empty))).toBe("timeout");
});

it("distinguishes valid empty results from damaged DTOs, including nested fields", () => {
  expect(validateOverview(overview, "invalid")).toBe(overview);
  const empty = { managed: [], discovered: [] };
  expect(validateOverview(empty, "invalid")).toBe(empty);
  for (const value of [
    null, {}, { ...overview, managed: {} }, { ...overview, discovered: [null] },
    { ...overview, managed: [server, server] }, { ...overview, discovered: [group, group] },
    { ...overview, managed: [{ ...server, server: { ...server.server, transport: { type: "stdio" } } }] },
    { ...overview, discovered: [{ ...group, instances: [{}] }] },
  ]) {
    expect(() => validateOverview(value as typeof overview, "invalid")).toThrow("invalid");
  }
});
