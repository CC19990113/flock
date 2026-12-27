import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { bridgeCommand, cloudTarget, cloudTokenRequest } from "../../../../src/cloudKits";
import { getMessages } from "../../../../src/i18n";
import { resolveLocale } from "../../../../src/preferences";
import { assertMessageParity, DesktopProvider, type Desktop } from "../../../../src/runtime";
import type { PeerStatusSummary } from "../../../../src/types";
import type { ProvisionState } from "../../../../src/features/federation/cloud/model";
import { CloudSetup } from "../../../../src/features/federation/cloud/view";
import { cloudMessages } from "../../../../src/features/federation/cloud/view/messages";
import { addressPlan, registrationFor, runProvision } from "../../../../src/features/federation/cloud/view/provision";
import { KitDelivery } from "../../../../src/features/federation/cloud/view/Delivery";
import { federation, peer } from "../../shared/data";
import { initial, retry, start, target } from "./cases";

const scopes = ["federation:info", "federation:peers", "federation:dispatch", "federation:rooms:read"];
const pull = ["cloud:inbox", "cloud:reply"];
const response = {
  token: "fixture-one-time",
  summary: {
    label: "Bot 1", id: "credential-1", token_preview: "fixture-preview",
    scopes, remote_node_id: "bot-1", created_at: 1_750_000_000,
  },
};
const savedStatus = {
  ...federation,
  config: { ...federation.config, external_url: start.savedUrl, allowed_hosts: ["internal.test", "hub.test"] },
};

describe("CloudSetup protocol", () => {
  it("does not broaden token scopes or change bridge commands", () => {
    expect(cloudTokenRequest(cloudTarget("generic", ""))).toEqual({
      label: "muse", remote_node_id: "muse", preset: "cloud_peer", scopes: [...scopes, ...pull],
    });
    expect(cloudTokenRequest(cloudTarget("gptbots-tool", " Bot 1 "))).toEqual({
      label: "Bot 1 (gptbots-tool)", remote_node_id: "bot-1", preset: "cloud_peer", scopes,
    });
    for (const provider of ["gptbots-bridge", "grok-bridge"] as const) {
      const item = cloudTarget(provider, " Team A / 2 ");
      expect(cloudTokenRequest(item).scopes).toEqual(pull);
      expect(bridgeCommand(provider, item.nodeId)).toBe(provider === "gptbots-bridge"
        ? "flock cloud-bridge gptbots --peer team-a-2 --region sg"
        : "flock cloud-bridge grok --peer team-a-2 --model MODEL_ID");
    }
  });

  it("uses the same address for the allowlist, server and generated schema", () => {
    const unsaved = addressPlan(savedStatus, target, " https://Edge.TEST:8443/path/// ");
    expect(unsaved.ready).toBe(false);
    expect(unsaved.patch).toEqual({
      external_url: "https://edge.test:8443/path", enabled: true,
      allowed_hosts: ["internal.test", "hub.test", "edge.test:8443"],
    });
    const saved = addressPlan({ ...savedStatus, config: {
      ...savedStatus.config, ...unsaved.patch,
    } }, target, "https://edge.test:8443/path/");
    expect(saved.ready).toBe(true);
    expect(saved.patch).toBeNull();
    if (!saved.saved.ok || !saved.saved.schema) throw new Error("missing schema");
    expect(JSON.parse(saved.saved.schema).servers[0].url).toBe(unsaved.patch?.external_url);
    expect(addressPlan(savedStatus, target, "https://hub.test/new").patch?.allowed_hosts)
      .toEqual(savedStatus.config.allowed_hosts);
    expect(addressPlan(savedStatus, target, "  ").patch).toEqual({ external_url: null });
    for (const value of ["http://hub.test", "https://hub.test/?key=fixture", "https://x:y@hub.test"]) {
      expect(addressPlan(savedStatus, target, value)).toMatchObject({ patch: null, ready: false });
    }
  });

  it("only uses LAN fallback for unconfigured generic kits and needs no external URL for bridges", () => {
    const lan = { ...federation, lan_urls: ["http://192.168.1.23:47200"] };
    const generic = cloudTarget("generic", "");
    expect(addressPlan(lan, generic, null)).toMatchObject({ ready: true, savedUrl: lan.lan_urls[0] });
    expect(addressPlan(lan, target, null).ready).toBe(false);
    expect(addressPlan({ ...lan, config: { ...lan.config, external_url: "bad" } }, generic, null).ready).toBe(false);
    expect(addressPlan(federation, cloudTarget("gptbots-bridge", ""), "bad"))
      .toMatchObject({ ready: true, patch: null });
  });

  it("never replaces a non-cloud peer and preserves existing permissions during normalization", () => {
    expect(registrationFor(target, undefined).kind).toBe("unavailable");
    expect(registrationFor(target, [{ ...peer, id: target.nodeId }]).kind).toBe("conflict");
    const existing: PeerStatusSummary = {
      ...peer, id: target.nodeId, harness_kind: "cloud", aliases: ["original"],
      endpoint: { kind: "cloud_pull", node_id: "old", token_id: "obsolete" },
    };
    const plan = registrationFor(target, [existing]);
    expect(plan).toEqual({ kind: "save", mode: "normalize", profile: {
      id: target.nodeId, display_name: peer.display_name, permissions: peer.permissions,
      capabilities: peer.capabilities, description: peer.description, aliases: ["original"],
      harness_kind: "cloud", endpoint: { kind: "cloud_pull", node_id: target.nodeId },
    } });
    expect(registrationFor(target, [{ ...existing, endpoint: { kind: "cloud_pull", node_id: target.nodeId } }]))
      .toEqual({ kind: "existing" });
    for (const provider of ["generic", "gptbots-bridge", "grok-bridge", "gptbots-tool"] as const) {
      expect(registrationFor({ ...target, provider }, [])).toMatchObject({ kind: "save", mode: "create", profile: {
        id: target.nodeId, endpoint: { kind: "cloud_pull", node_id: target.nodeId },
        permissions: { can_be_called: provider !== "gptbots-tool", can_initiate: true },
      } });
    }
  });
});

describe("CloudSetup delivery", () => {
  it("issues once, attempts registration twice, and never publishes a credential or diagnostic", async () => {
    const states: ProvisionState[] = [];
    const actions = {
      issue: vi.fn(async () => response),
      deliver: vi.fn(),
      register: vi.fn(async () => {}).mockRejectedValueOnce(new Error(response.token)),
      publish: (state: ProvisionState) => states.push(state),
    };
    await runProvision(initial, start, actions);
    expect(states.at(-1)?.phase).toBe("registrationFailed");
    await runProvision(states.at(-1)!, { ...start, requestId: 2 }, actions);
    await runProvision(states.at(-1)!, retry, actions);
    expect(states.map(state => state.phase)).toEqual([
      "issuing", "registering", "registrationFailed", "registering", "complete",
    ]);
    expect(actions.issue).toHaveBeenCalledTimes(1);
    expect(actions.issue).toHaveBeenCalledWith(cloudTokenRequest(target));
    expect(actions.deliver).toHaveBeenCalledTimes(1);
    expect(actions.deliver).toHaveBeenCalledWith(response.summary.id, response.token);
    expect(actions.register.mock.calls).toEqual([[target], [target]]);
    for (const value of [response.token, response.summary.token_preview, start.savedUrl]) {
      expect(JSON.stringify(states)).not.toContain(value);
    }
  });

  it("does not deliver or register after failed, malformed or mismatched issuance", async () => {
    for (const issue of [
      async () => { throw new Error(response.token); },
      async () => ({ ...response, token: "" }),
      async () => ({ ...response, summary: { ...response.summary, remote_node_id: "other" } }),
    ]) {
      const publish = vi.fn();
      const register = vi.fn();
      const deliver = vi.fn();
      await runProvision(initial, start, { issue, register, deliver, publish });
      expect(publish).toHaveBeenLastCalledWith({ scopeId: 7, requestId: 1, phase: "issueFailed", target });
      expect(register).not.toHaveBeenCalled();
      expect(deliver).not.toHaveBeenCalled();
    }
  });

  it("keeps bilingual messages aligned and renders the public entry without writes", () => {
    assertMessageParity(cloudMessages["zh-CN"], cloudMessages.en);
    const onSavePeer = vi.fn();
    const onRefresh = vi.fn();
    const desktop: Desktop = {
      scopeId: 0, route: { tab: "federation" }, navigate: vi.fn(), subscribeWs: vi.fn(),
      online: false, paused: false, sleeping: false,
    };
    const html = renderToStaticMarkup(
      <PreferencesProvider>
        <DesktopProvider value={desktop}>
          <CloudSetup online={false} peers={[peer]} onSavePeer={onSavePeer} onRefresh={onRefresh}
            status={{ ...savedStatus, config: { ...savedStatus.config, inbound_tokens: [
              response.summary, { ...response.summary, id: "other", label: "full-access", scopes: ["federation"] },
            ] } }} />
        </DesktopProvider>
      </PreferencesProvider>,
    );
    expect(html).toContain('role="status"');
    expect(html).toContain(response.summary.token_preview);
    expect(html).not.toContain("full-access");
    expect(html).not.toContain(response.token);
    expect(html).toMatch(/<button(?=[^>]*disabled="")(?=[^>]*data-variant="primary")/);
    expect(onSavePeer).not.toHaveBeenCalled();
    expect(onRefresh).not.toHaveBeenCalled();
  });

  it("uses the issuance address for delivery and only shows plaintext on the original mount", () => {
    const state = { ...retry, target: cloudTarget("generic", "Bot 1"), phase: "registrationFailed" as const };
    const render = (visible: boolean) => renderToStaticMarkup(
      <PreferencesProvider>
        <KitDelivery state={state} delivery={visible ? {
          token: response.token, baseUrl: start.savedUrl,
        } : null} />
      </PreferencesProvider>,
    );
    const html = render(true);
    expect(html).toContain(start.savedUrl + "/api/v1/federation/skill");
    expect(html).toContain(response.token);
    expect(html).toContain(getMessages(resolveLocale("system")).federation.copyTokenBtn);
    expect(render(false)).not.toContain(response.token);
  });
});
