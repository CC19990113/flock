import { act, StrictMode, type FormEvent } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { RosterPage, type RosterPageProps } from "../../../../src/features/roster";
import { RosterView } from "../../../../src/components/RosterView";
import { useRosterEditor } from "../../../../src/features/roster/view/useRosterEditor";
import type { PeerProfile, PeerStatusSummary } from "../../../../src/types";
import { harness, peer } from "../../shared/data";

vi.mock("../../../../src/PreferencesContext", async () => {
  const { getMessages } = await import("../../../../src/i18n");
  const t = getMessages("en");
  return { usePreferences: () => ({ t, resolvedLocale: "en" }) };
});
vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }));

function remote(id: string): PeerStatusSummary {
  return {
    ...peer, id, display_name: "Remote " + id, harness_kind: "remote",
    endpoint: {
      kind: "remote", url: "https://example.invalid/" + id,
      remote_hub_id: "hub-2", remote_peer_id: "other-" + id,
    },
  };
}
const first = remote("remote-1");
const second = remote("remote-2");
const peers = [peer, first, second];

function props() {
  return {
    peers, harnesses: [harness], onOpenHub: vi.fn<(id: string) => void>(),
    onDeletePeer: vi.fn(async (_id: string) => {}),
    onSavePeer: vi.fn(async (_profile: PeerProfile) => {}),
  };
}

function deferred() {
  let resolve!: () => void;
  let reject!: (reason: Error) => void;
  const promise = new Promise<void>((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

let root: ReturnType<typeof createRoot> | undefined;
let editor: ReturnType<typeof useRosterEditor>;

// The Vitest suite uses Node. Exercise the actual shared hook under StrictMode
// with an empty React root, without installing a DOM or starting a browser.
function Probe(input: RosterPageProps) {
  editor = useRosterEditor(input);
  return null;
}

async function render(input: RosterPageProps) {
  if (!root) {
    const doc = Object.assign(new EventTarget(), { nodeType: 9 });
    const container = Object.assign(new EventTarget(), { nodeType: 1, tagName: "DIV", ownerDocument: doc });
    vi.stubGlobal("document", doc);
    vi.stubGlobal("window", Object.assign(new EventTarget(), { document: doc, HTMLIFrameElement: class {} }));
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    root = createRoot(container as unknown as HTMLElement);
  }
  await act(async () => root!.render(<StrictMode><Probe {...input} /></StrictMode>));
}

afterEach(async () => {
  await act(async () => root?.unmount());
  root = undefined;
});

const hub = { type: "hub", hubId: "hub-2" } as const;
const submitEvent = { preventDefault() {} } as FormEvent;

describe("roster selection and unsaved changes", () => {
  it("opens the linked remote inspector even in the initial single-pane layout", () => {
    const input = props();
    const html = renderToStaticMarkup(<RosterPage {...input} peerId={second.id} />);
    expect(html).toContain('id="roster-peer-id"');
    expect(html).toContain('value="remote-2"');
    expect(html).toContain('value="other-remote-2"');
    expect(html).not.toContain(first.display_name);
    expect(renderToStaticMarkup(<RosterPage {...input} />)).toContain(peer.display_name);
    expect(renderToStaticMarkup(<RosterView {...input} />)).toContain(peer.display_name);
    const fallback = renderToStaticMarkup(<RosterView {...input} peerId={second.id} />);
    expect(fallback).toContain('value="remote-2"');
    expect(fallback).toMatch(/aria-current="true"[^>]*>[\s\S]*?Remote remote-2/);
    expect(fallback).not.toContain('value="remote-1"');
    expect(input.onSavePeer).not.toHaveBeenCalled();
    expect(input.onOpenHub).not.toHaveBeenCalled();
  });

  it("consumes a delayed target once and guards later same-page route changes", async () => {
    const input = { ...props(), peerId: second.id };
    await render({ ...input, peers: [peer, first] });
    await render(input);
    expect(editor.activeTab).toBe("remote");
    expect(editor.filteredPeers.map(item => item.id)).toEqual([first.id, second.id]);
    expect(editor.selectedId).toBe(second.id);
    expect(editor.current?.id).toBe(second.id);
    expect(editor.showDetail).toBe(true);
    await act(async () => editor.requestLeave({ type: "peer", id: first.id }));
    await render({ ...input, peers: [...peers] });
    expect(editor.selectedId).toBe(first.id);
    await act(async () => editor.updateCurrent({ display_name: "Keep" }));
    await render({ ...input, peerId: peer.id });
    expect(editor.leaveDialog.open).toBe(true);
    await act(async () => editor.leaveDialog.stay());
    await render({ ...input, peerId: peer.id, peers: [...peers] });
    expect(editor.leaveDialog.open).toBe(false);
    expect(editor.current?.display_name).toBe("Keep");
    await render(input);
    await act(async () => editor.leaveDialog.discard());
    expect(editor.selectedId).toBe(second.id);
    expect(editor.current?.display_name).toBe(second.display_name);
  });

  it("stays without writing, discards without writing, and leaves a clean form directly", async () => {
    const input = { ...props(), peerId: second.id };
    await render(input);
    await act(async () => editor.updateCurrent({ description: "draft" }));
    await act(async () => editor.requestLeave(hub));
    expect(editor.leaveDialog.open).toBe(true);
    await act(async () => editor.leaveDialog.stay());
    expect(editor.current?.description).toBe("draft");
    expect(input.onOpenHub).not.toHaveBeenCalled();
    await act(async () => editor.requestLeave(hub));
    await act(async () => editor.leaveDialog.discard());
    expect(editor.current?.description).toBe(second.description);
    expect(input.onOpenHub.mock.calls).toEqual([["hub-2"]]);
    await act(async () => editor.requestLeave(hub));
    expect(input.onOpenHub.mock.calls).toEqual([["hub-2"], ["hub-2"]]);
    expect(input.onSavePeer).not.toHaveBeenCalled();
  });

  it("keeps the draft and destination on failure and navigates once after a successful retry", async () => {
    const input = { ...props(), peerId: second.id };
    const retry = deferred();
    input.onSavePeer.mockRejectedValueOnce(new Error("offline")).mockReturnValueOnce(retry.promise);
    await render(input);
    await act(async () => editor.updateCurrent({ display_name: "  Changed  " }));
    await act(async () => editor.requestLeave(hub));
    await act(async () => editor.leaveDialog.save());
    expect(editor.current?.display_name).toBe("  Changed  ");
    expect(editor.selectedRecord?.saveError).toBe("offline");
    expect(editor.leaveDialog.open).toBe(true);
    await act(async () => {
      editor.leaveDialog.save();
      editor.leaveDialog.save();
      editor.leaveDialog.discard();
    });
    expect(editor.leaveDialog.busy).toBe(true);
    expect(input.onSavePeer).toHaveBeenCalledTimes(2);
    expect(input.onSavePeer.mock.calls[1][0]).toMatchObject({ id: second.id, display_name: "Changed" });
    expect(input.onOpenHub).not.toHaveBeenCalled();
    await act(async () => retry.resolve());
    expect(input.onOpenHub.mock.calls).toEqual([["hub-2"]]);
    expect(editor.leaveDialog.open).toBe(false);
    expect(editor.current?.display_name).toBe("Changed");
  });

  it("protects uncommitted tag inputs and keeps invalid aliases on the current peer", async () => {
    const input = { ...props(), peerId: second.id };
    await render(input);
    await act(async () => editor.setNewAlias("all"));
    await act(async () => editor.requestLeave(hub));
    await act(async () => editor.leaveDialog.save());
    expect(input.onSavePeer).not.toHaveBeenCalled();
    expect(input.onOpenHub).not.toHaveBeenCalled();
    expect(editor.newAlias).toBe("all");
    await act(async () => editor.leaveDialog.stay());
    await act(async () => {
      editor.setNewAlias("@alias1, alias2");
      editor.setNewCapability("review");
    });
    await act(async () => editor.requestLeave(hub));
    await act(async () => editor.leaveDialog.save());
    expect(input.onSavePeer.mock.calls[0][0]).toMatchObject({
      id: second.id, aliases: ["alias1", "alias2"], capabilities: ["review"],
    });
    expect(input.onOpenHub.mock.calls).toEqual([["hub-2"]]);
  });
});

describe("Codex permission mode", () => {
  it("replaces the skip switch only for Codex in both roster views", () => {
    const input = { ...props(), peerId: peer.id };
    const other: PeerStatusSummary = { ...peer, harness_kind: "grok" };
    for (const View of [RosterPage, RosterView]) {
      const codex = renderToStaticMarkup(<View {...input} />);
      expect(codex).toContain('id="roster-codex-permission-mode"');
      expect(codex.match(/role="switch"/g)).toHaveLength(4);
      const legacy = renderToStaticMarkup(<View {...input} peers={[other]} />);
      expect(legacy).not.toContain('id="roster-codex-permission-mode"');
      expect(legacy.match(/role="switch"/g)).toHaveLength(5);
    }
  });

  it.each([
    [undefined, false, "default"],
    [null, true, "dangerously_bypass"],
    ["never", true, "never"],
    ["dangerously_bypass", false, "dangerously_bypass"],
  ] as const)("resolves mode %s with skip_permissions=%s without writing", async (mode, skip, expected) => {
    const permissions = { ...peer.permissions, codex_permission_mode: mode, skip_permissions: skip };
    const input = { ...props(), peers: [{ ...peer, permissions }] };
    await render(input);
    expect(editor.codexPermission?.selected.value).toBe(expected);
    expect(input.onSavePeer).not.toHaveBeenCalled();
  });

  it("restores legacy bypass on discard after a failed change to a sandboxed mode", async () => {
    const legacy = { codex_permission_mode: null, skip_permissions: true };
    const input = { ...props(), peers: [{ ...peer, permissions: { ...peer.permissions, ...legacy } }] };
    input.onSavePeer.mockRejectedValueOnce(new Error("offline"));
    await render(input);
    await act(async () => editor.codexPermission!.onChange("never"));
    await act(async () => editor.submit(submitEvent));
    const changed = { codex_permission_mode: "never", skip_permissions: false };
    expect(input.onSavePeer.mock.calls[0][0].permissions).toMatchObject(changed);
    expect(editor.current?.permissions).toMatchObject(changed);
    expect(editor.selectedRecord?.permission.confirmed).toMatchObject(legacy);
    await act(async () => editor.requestLeave(hub));
    await act(async () => editor.leaveDialog.discard());
    expect(editor.current?.permissions).toMatchObject(legacy);
    expect(editor.codexPermission?.selected.value).toBe("dangerously_bypass");
    expect(input.onSavePeer).toHaveBeenCalledTimes(1);
  });

  it("saves the mode and legacy flag together without leaking staged changes into switch writes", async () => {
    const input = props();
    await render(input);
    expect(editor.codexPermission?.options.map(option => option.value)).toEqual([
      "default", "never", "approve_for_me", "dangerously_bypass",
    ]);
    await act(async () => editor.codexPermission!.onChange("dangerously_bypass"));
    await render({ ...input, peers: [...peers] });
    await act(async () => editor.updatePermission("can_initiate", false));
    expect(input.onSavePeer).toHaveBeenCalledTimes(1);
    expect(input.onSavePeer.mock.calls[0][0].permissions.codex_permission_mode).toBeUndefined();
    expect(input.onSavePeer.mock.calls[0][0].permissions.skip_permissions).toBeFalsy();
    for (const mode of ["dangerously_bypass", "approve_for_me", "never", "default"]) {
      if (mode !== "dangerously_bypass") await act(async () => editor.codexPermission!.onChange(mode));
      const expected = { codex_permission_mode: mode, skip_permissions: mode === "dangerously_bypass", can_initiate: false };
      expect(editor.current?.permissions).toMatchObject(expected);
      await act(async () => editor.submit(submitEvent));
      expect(input.onSavePeer.mock.calls.at(-1)?.[0].permissions).toMatchObject(expected);
      expect(editor.current?.permissions).toMatchObject(expected);
      expect(editor.selectedRecord?.permission.confirmed).toMatchObject(expected);
    }
    expect(input.onSavePeer).toHaveBeenCalledTimes(5);
  });
});

describe("shared legacy and workspace writer", () => {
  it("does not leave for the Hub or submit a stale profile while permission writes are queued", async () => {
    const input = { ...props(), peerId: second.id };
    const a = deferred();
    const b = deferred();
    input.onSavePeer.mockReturnValueOnce(a.promise).mockReturnValueOnce(b.promise);
    await render(input);
    await act(async () => editor.updateCurrent({ description: "Local edit" }));
    await act(async () => {
      void editor.updatePermission("can_initiate", false);
      void editor.updatePermission("allow_reuse_session", false);
      editor.requestLeave(hub);
      editor.submit(submitEvent);
    });
    await act(async () => a.resolve());
    await act(async () => editor.requestLeave(hub));
    expect(editor.leaveDialog.open).toBe(false);
    expect(input.onOpenHub).not.toHaveBeenCalled();
    await act(async () => b.resolve());
    expect(input.onSavePeer).toHaveBeenCalledTimes(2);
    await act(async () => editor.requestLeave(hub));
    await act(async () => editor.leaveDialog.discard());
    expect(input.onOpenHub.mock.calls).toEqual([["hub-2"]]);
    expect(editor.current?.description).toBe(second.description);
    expect(editor.current?.permissions).toMatchObject({ can_initiate: false, allow_reuse_session: false });
  });

  it.each(["first", "second"])("serializes keys and rolls back only the failed %s switch", async failed => {
    const input = props();
    const a = deferred();
    const b = deferred();
    input.onSavePeer.mockReturnValueOnce(a.promise).mockReturnValueOnce(b.promise);
    await render(input);
    await act(async () => editor.updateCurrent({
      display_name: "Unsaved name", permissions: { allowed_callers: ["editor"] },
    }));
    await act(async () => {
      void editor.updatePermission("can_be_called", false);
      void editor.updatePermission("can_initiate", false);
      editor.submit(submitEvent);
      editor.requestLeave({ type: "new" });
    });
    expect(editor.busy).toBe(true);
    expect(editor.leaveDialog.open).toBe(false);
    expect(editor.current?.permissions).toMatchObject({ can_be_called: false, can_initiate: false });
    expect(input.onSavePeer).toHaveBeenCalledTimes(1);
    expect(input.onSavePeer.mock.calls[0][0]).toMatchObject({
      display_name: peer.display_name,
      permissions: { can_be_called: false, can_initiate: true, allowed_callers: null },
    });
    const refresh = { ...peer, description: "Refreshed", display_name: "Server name" };
    await render({ ...input, peers: [refresh, first, second] });
    await act(async () => {
      if (failed === "first") a.reject(new Error("denied"));
      else a.resolve();
    });
    expect(input.onSavePeer).toHaveBeenCalledTimes(2);
    expect(input.onSavePeer.mock.calls[1][0]).toMatchObject({
      id: peer.id, display_name: "Server name", description: "Refreshed",
      permissions: { can_be_called: failed === "first", can_initiate: false, allowed_callers: null },
    });
    await act(async () => {
      if (failed === "second") b.reject(new Error("denied"));
      else b.resolve();
    });
    expect(editor.busy).toBe(false);
    expect(editor.selectedRecord?.permission.error).toBe("denied");
    expect(editor.current).toMatchObject({
      id: peer.id, display_name: "Unsaved name", description: "Refreshed",
      permissions: {
        can_be_called: failed === "first", can_initiate: failed === "second", allowed_callers: ["editor"],
      },
    });
    await act(async () => editor.requestLeave({ type: "tab", tab: "remote" }));
    expect(editor.leaveDialog.open).toBe(true);
    await act(async () => editor.leaveDialog.save());
    expect(input.onSavePeer.mock.calls[2][0]).toMatchObject({
      display_name: "Unsaved name",
      permissions: {
        can_be_called: failed === "first", can_initiate: failed === "second", allowed_callers: ["editor"],
      },
    });
    expect(editor.selectedId).toBe(first.id);
  });

  it("locks permission, save, delete and Hub navigation against conflicting operations", async () => {
    const input = { ...props(), peerId: second.id };
    const save = deferred();
    const deletion = deferred();
    input.onSavePeer.mockReturnValueOnce(save.promise);
    input.onDeletePeer.mockReturnValueOnce(deletion.promise);
    await render(input);
    await act(async () => editor.updateCurrent({ description: "Changed" }));
    await act(async () => {
      editor.submit(submitEvent);
      editor.submit(submitEvent);
      void editor.updatePermission("allow_new_session", false);
      editor.requestLeave(hub);
    });
    expect(input.onSavePeer).toHaveBeenCalledTimes(1);
    expect(input.onOpenHub).not.toHaveBeenCalled();
    await act(async () => editor.updateCurrent({ description: "Edited again" }));
    await act(async () => save.resolve());
    expect(editor.current?.description).toBe("Edited again");
    await act(async () => editor.setDeleteOpen(true));
    await act(async () => {
      void editor.confirmDelete();
      void editor.confirmDelete();
      void editor.updatePermission("allow_new_session", false);
      editor.requestLeave(hub);
      editor.submit(submitEvent);
    });
    expect(input.onDeletePeer.mock.calls).toEqual([[second.id]]);
    expect(input.onSavePeer).toHaveBeenCalledTimes(1);
    expect(input.onOpenHub).not.toHaveBeenCalled();
    await act(async () => deletion.resolve());
  });
});
