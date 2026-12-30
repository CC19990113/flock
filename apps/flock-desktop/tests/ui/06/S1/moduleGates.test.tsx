import { act, type ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { keyboardHost, unmount } from "../../shared/keyboardHost";
import { NewRoomDialog } from "../../../../src/features/rooms/composer/NewRoomDialog";
import { NewRoomDialogV2 } from "../../../../src/features/rooms/composer/v2/NewRoomDialogV2";
import { api } from "../../../../src/api";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { SessionGraphView } from "../../../../src/components/SessionGraphView";
import { ModulesPage } from "../../../../src/features/modules/ModulesPage";
import { setModulesSnapshot } from "../../../../src/features/modules/store";
import type { ModuleStatusSnapshot } from "../../../../src/types";

// Keep the real forms and their submit handlers. Replace portal/focus primitives
// that require a browser with plain controls for the in-process keyboard host.
vi.mock("@/app/SettingsCenter", () => ({ useSettingsCenter: () => ({ openSettings: vi.fn() }) }));
vi.mock("@heroui/react", () => ({
  Button: ({
    children,
    isDisabled,
    onPress,
    variant: _variant,
    size: _size,
    type = "button",
    className,
  }: {
    children?: ReactNode;
    isDisabled?: boolean;
    onPress?: () => void;
    variant?: string;
    size?: string;
    type?: "button" | "submit" | "reset";
    className?: string;
  }) => (
    <button type={type} disabled={isDisabled} onClick={onPress} className={className}>
      {children}
    </button>
  ),
  Chip: Object.assign(
    ({ children }: { children?: ReactNode }) => <span>{children}</span>,
    { Label: ({ children }: { children?: ReactNode }) => <span>{children}</span> },
  ),
}));
vi.mock("@/components/ui/Dialog", () => ({
  DialogRoot: ({ children }: { children: ReactNode }) => <div>{children}</div>,
  DialogContent: "div", DialogHeader: "div", DialogTitle: "div",
  DialogFooter: "div", DialogDescription: "div",
}));
vi.mock("@/components/ui/scroll-area", () => ({ ScrollArea: "div" }));
vi.mock("@/components/ui/avatar", () => ({ Avatar: "span", AvatarFallback: "span" }));
vi.mock("@/components/ui/Switch", () => ({
  Switch: ({ id, checked, onCheckedChange }) => (
    <button role="switch" id={id} aria-checked={checked} onClick={() => onCheckedChange(!checked)} />
  ),
}));
vi.mock("@/components/ui", async () => ({
  Button: ({ busy: _busy, ...props }) => <button {...props} />,
  ConfirmDialog: ({ open, onConfirm }) => open ? <button onClick={onConfirm}>Confirm removal</button> : null,
  Dialog: ({ children, footer }: { children: ReactNode; footer: ReactNode }) => <div>{children}{footer}</div>,
  Field: ({ children, label, htmlFor }) => <div><label htmlFor={htmlFor}>{label}</label>{children}</div>,
  MultiSelectDropdown: ({ onChange }) => <button role="checkbox" onClick={() => onChange(["peer"])} />,
  UiSwitch: (await import("@/components/ui/Switch")).Switch,
}));

vi.mock("@/components/memory/MemoryCommandDeck", () => ({
  MemoryCommandDeck: ({ query, onQueryChange, onToggleVault, onSubmit }) => (
    <form onSubmit={onSubmit}>
      <label htmlFor="query">Query</label>
      <input id="query" value={query} onChange={event => onQueryChange(event.currentTarget.value)} />
      {onToggleVault && <button type="button" onClick={onToggleVault}>Vault</button>}
    </form>
  ),
}));
vi.mock("@/components/memory/MemoryDashboard", () => ({ MemoryDashboard: () => null, MemoryWarnings: () => null }));
vi.mock("@/components/memory/MemoryFeed", () => ({ MemoryFeed: () => <div>Core search results</div> }));
vi.mock("@/components/memory/SendMemoryDialog", () => ({ SendMemoryDialog: () => null }));

const ready = { id: "worktree", installed: true, enabled: true, running: true } as ModuleStatusSnapshot;

afterEach(async () => {
  await unmount();
  setModulesSnapshot(null);
});

it("invalidates uninstall confirmation on disconnect, a busy module or a changed source", async () => {
  const ui = await keyboardHost();
  const uninstall = vi.fn();
  const render = (online = true, busy = false, source: ModuleStatusSnapshot["install_source"] = "npm") =>
    ui.render(<PreferencesProvider>
      <ModulesPage online={online} loading={false} error={null}
        modules={[{ ...ready, install_source: source, descriptor: {
          id: "worktree", display_name: "Worktree", dependencies: [], mcp_tools: [], cli_aliases: [],
          description: "", binary_name: "flock-worktree", npm_package: "@flock-hub/worktree",
          standalone_capable: true,
        } }]}
        busyById={busy ? { worktree: "update" } : {}}
        onUninstall={uninstall} onUpdate={vi.fn()} onRefresh={vi.fn()}
        onToggleEnabled={vi.fn()} onInstall={vi.fn()} />
    </PreferencesProvider>);
  for (const invalidate of [
    () => render(false), () => render(true, true), () => render(true, false, "release"),
    () => render(true, false, "custom"),
  ]) {
    await render();
    await ui.click("Uninstall");
    expect(ui.button("Confirm removal")).toBeDefined();
    await invalidate();
    expect(ui.button("Confirm removal")).toBeUndefined();
    await render();
    expect(ui.button("Confirm removal")).toBeUndefined();
  }
  expect(uninstall).not.toHaveBeenCalled();
  await ui.click("Uninstall");
  await ui.click("Confirm removal");
  expect(uninstall).toHaveBeenCalledWith("worktree");
});

it("keeps core search working and the Vault draft mounted while Memory is stopped", async () => {
  const ui = await keyboardHost();
  const memory = { ...ready, id: "memory" as const };
  setModulesSnapshot([memory]);
  vi.spyOn(api, "sessionGraphStatus").mockResolvedValue({ indexed: true });
  const query = vi.spyOn(api, "querySessionGraph").mockImplementation(async ({ operation }) =>
    ({ operation, workspaces: [], cards: [], hits: [], total: 0 }));
  const list = vi.spyOn(api, "vaultList").mockImplementation(async () =>
    ({ notes: [], total: 0, memory_md: "", etag: "initial" }));
  await ui.render(<PreferencesProvider><SessionGraphView online /></PreferencesProvider>);
  await ui.click("Vault");
  await ui.click("New note");
  await ui.change("Markdown body", "Unsaved text");
  await act(async () => setModulesSnapshot([{ ...memory, running: false }]));
  expect(ui.button("Vault")).toBeUndefined();
  await ui.change("Query", "needle");
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(query).toHaveBeenCalledWith(expect.objectContaining({ query: "needle" }));
  expect(ui.container.textContent).toContain("Core search results");
  expect(list).toHaveBeenCalledTimes(1);
  await act(async () => setModulesSnapshot([memory]));
  await ui.click("Vault");
  expect(ui.field("Markdown body").value).toBe("Unsaved text");
});

describe.each([["classic", NewRoomDialog], ["v2", NewRoomDialogV2]] as const)("%s worktree isolation", (_, Dialog) => {
  it.each(["restore", "opt out"])("blocks a disabled module without losing the draft: %s", async choice => {
    const ui = await keyboardHost();
    const create = vi.fn();
    setModulesSnapshot([ready]);
    await ui.render(<Dialog open peers={[{ id: "peer", display_name: "Peer", online: true }]}
      onOpenChange={vi.fn()} onCreateRoom={create} />);
    await ui.fire(ui.role("checkbox")[0], "click");
    await ui.fire(ui.role("switch")[0], "click");
    await ui.change("Worktree name", "isolated");
    expect(ui.button("Create room").attrs.has("disabled")).toBe(false);
    for (const snapshot of [null, [{ ...ready, enabled: false }]]) {
      await act(async () => setModulesSnapshot(snapshot));
      expect(ui.button("Create room").attrs.has("disabled")).toBe(true);
      expect(ui.field("Worktree name").value).toBe("isolated");
      expect(create).not.toHaveBeenCalled();
    }
    if (choice === "restore") await act(async () => setModulesSnapshot([ready]));
    else await ui.fire(ui.role("switch")[0], "click");
    await ui.click("Create room");
    expect(create).toHaveBeenCalledTimes(1);
    expect(create.mock.calls[0][0].worktree?.name).toBe(choice === "restore" ? "isolated" : undefined);
  });
});
