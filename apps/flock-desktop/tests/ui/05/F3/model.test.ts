import { describe, expect, it } from "vitest";
import { gptBotsSchema } from "../../../../src/cloudKits";
import {
  reduceProvision, validateProviderUrl, type ProvisionState,
} from "../../../../src/features/federation/cloud/model";
import { failed, flows, initial, issued, registered, retry, sensitiveEvents, start, target, urlCases } from "./cases";

describe("cloud provider addresses", () => {
  for (const row of urlCases) {
    it(row.provider + " — " + String(row.url), () => {
      const { provider, url } = row;
      const result = validateProviderUrl(provider, url, target.nodeId);
      const next = reduceProvision(initial, { ...start, provider, savedUrl: url });
      const schema = provider === "gptbots-tool" ? gptBotsSchema(url ?? "", target.nodeId) : null;
      if ("error" in row) {
        expect(result).toEqual({ ok: false, reason: row.error });
        if (provider === "gptbots-tool") expect(schema).toBeNull();
        expect(next).toBe(initial);
        return;
      }

      expect(result).toEqual({ ok: true, baseUrl: row.baseUrl, host: row.host, schema });
      expect(next.phase).toBe("issuing");
      if (provider === "gptbots-tool") {
        if (!result.ok || !result.schema) throw new Error("Expected GPTBots OpenAPI schema");
        const spec = JSON.parse(result.schema);
        expect(spec.servers[0].url).toBe(row.baseUrl);
        const body = spec.paths["/api/v1/federation/dispatch"].post.requestBody;
        const fields = body.content["application/json"].schema.properties;
        expect(fields.origin_node_id.enum).toEqual([target.nodeId]);
        expect(fields.origin_peer_id.enum).toEqual([target.nodeId]);
      }
    });
  }

  it("requires the draft and saved endpoint to agree after normalization", () => {
    for (const draftUrl of ["", "http://hub.test/edge", "https://other.test/edge", "https://hub.test/new"]) {
      expect(reduceProvision(initial, { ...start, draftUrl })).toBe(initial);
    }
    expect(reduceProvision(initial, { ...start, draftUrl: " https://HUB.test:443/edge// " }).phase).toBe("issuing");
    expect(reduceProvision(initial, { ...start, savedUrl: null, draftUrl: start.savedUrl })).toBe(initial);
  });
});

describe("cloud provisioning", () => {
  for (const flow of flows) {
    it(flow.name, () => {
      let state: ProvisionState = initial;
      const writes: string[] = [];
      const phases: string[] = [];
      for (const event of flow.events) {
        const next = reduceProvision(state, event);
        if (next !== state && next.phase === "issuing") writes.push("issue");
        if (next !== state && next.phase === "registering") writes.push("register");
        phases.push(next.phase);
        state = next;
      }
      expect(phases).toEqual(flow.phases);
      expect(writes).toEqual(flow.writes);
    });
  }

  it("retains only the original public registration fields at every step", () => {
    let state: ProvisionState = initial;
    const phases = ["issuing", "registering", "registrationFailed", "registering", "complete"];
    const ids = [1, 2, 2, 3, 3];
    for (const [index, event] of sensitiveEvents.entries()) {
      state = reduceProvision(state, event);
      expect(state).toStrictEqual({ phase: phases[index], scopeId: 7, requestId: ids[index], target });
    }
  });

  it("does not keep diagnostics or response data on issue failure", () => {
    const issuing = reduceProvision(initial, start);
    const issueFailure = { ...issued, type: "issueFailed", error: "synthetic-error", token: "synthetic-token" } as const;
    const state = reduceProvision(issuing, issueFailure);
    expect(state).toStrictEqual({ phase: "issueFailed", scopeId: 7, requestId: 1, target });
    expect(reduceProvision(state, { ...retry, requestId: 1 })).toBe(state);
  });

  it("rejects cross-scope, out-of-order and busy reset events", () => {
    const issuing = reduceProvision(initial, start);
    expect(reduceProvision(issuing, { ...issued, scopeId: 6 })).toBe(issuing);
    expect(reduceProvision(issuing, { ...issued, type: "registered" })).toBe(issuing);
    expect(reduceProvision(issuing, { ...issued, type: "reset" })).toBe(issuing);
    const registering = reduceProvision(issuing, issued);
    expect(reduceProvision(registering, { ...registered, type: "issueFailed" })).toBe(registering);
    expect(reduceProvision(registering, { ...registered, type: "reset" })).toBe(registering);
    const partial = reduceProvision(registering, failed);
    expect(reduceProvision(partial, { ...retry, scopeId: 8 })).toBe(partial);
    expect(reduceProvision(partial, registered)).toBe(partial);
  });

  it("requires reset before another kit and retires old request IDs", () => {
    const registering = reduceProvision(reduceProvision(initial, start), issued);
    const complete = reduceProvision(registering, registered);
    expect(reduceProvision(complete, { ...start, requestId: 2 })).toBe(complete);
    const reset = reduceProvision(complete, { ...registered, type: "reset" });
    expect(reset).toEqual({ phase: "idle", scopeId: 7, requestId: 3 });
    expect(reduceProvision(reset, start)).toBe(reset);
    expect(reduceProvision(reset, { ...start, requestId: 3 }).phase).toBe("issuing");
  });
});
