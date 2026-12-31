import { useEffect, useId, useMemo, useState } from "react";
import { Check, Folder, GitBranch, Search } from "lucide-react";
import { Button as HeroButton, Chip } from "@heroui/react";
import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import {
  DialogRoot,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/Dialog";
import { Input } from "@/components/ui/input";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Switch } from "@/components/ui/Switch";
import { Textarea } from "@/components/ui/textarea";
import { cn } from "@/lib/utils";
import { getMessages } from "@/i18n";
import { useSettingsCenter } from "@/app/SettingsCenter";
import { canSubmitWorktree, useModuleActive } from "@/features/modules";
import { getComposerV2Messages, type ComposerV2Locale } from "./messages";
import {
  collectWorkspaceCandidates,
  defaultReuseWorktreeArtifacts,
  peerInitials,
  shortHarnessBadge,
  workspaceDisplayName,
  type ComposerV2Peer,
  type ComposerV2Session,
  type CreateRoomPayload,
} from "./model";

export interface NewRoomDialogV2Props {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  peers: readonly ComposerV2Peer[];
  sessions?: readonly ComposerV2Session[];
  workspaces?: readonly string[];
  /** Optional loader fetching known workspaces strictly for one selected peer. */
  loadPeerWorkspaces?: (peerId: string, signal?: AbortSignal) => Promise<string[]>;
  defaultCwd?: string | null;
  onCreateRoom: (payload: CreateRoomPayload) => void | Promise<void>;
  locale?: ComposerV2Locale;
  error?: string | null;
  busy?: boolean;
}

function errorMessage(error: unknown, fallback: string): string {
  return error instanceof Error && error.message.trim() ? error.message : fallback;
}

function safeIdPart(value: string): string {
  return value.replace(/[^A-Za-z0-9_-]+/g, "-") || "item";
}

export function NewRoomDialogV2({
  open,
  onOpenChange,
  peers,
  sessions = [],
  workspaces = [],
  loadPeerWorkspaces,
  defaultCwd,
  onCreateRoom,
  locale = "en",
  error,
  busy = false,
}: NewRoomDialogV2Props) {
  const messages = getComposerV2Messages(locale);
  const modMsg = getMessages(locale === "zh" ? "zh-CN" : "en").modules;
  const { openSettings } = useSettingsCenter();
  const worktreeModuleActive = useModuleActive("worktree");
  const instanceId = safeIdPart(useId());
  const fieldId = (suffix: string) => `${instanceId}-${suffix}`;

  const [selectedPeers, setSelectedPeers] = useState<string[]>([]);
  const [peerQuery, setPeerQuery] = useState("");
  const [title, setTitle] = useState("");
  const [cwd, setCwd] = useState(defaultCwd?.trim() ?? "");
  const [firstMessage, setFirstMessage] = useState("");
  const [worktreeEnabled, setWorktreeEnabled] = useState(false);
  const [reuseArtifacts, setReuseArtifacts] = useState(() => defaultReuseWorktreeArtifacts());
  const [worktreeName, setWorktreeName] = useState("");
  const [branch, setBranch] = useState("");
  const [repoRoot, setRepoRoot] = useState("");
  const [destination, setDestination] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);
  const [peerWorkspacesById, setPeerWorkspacesById] = useState<Record<string, string[]>>({});
  const [loadingWorkspaces, setLoadingWorkspaces] = useState(false);

  const explicitDefaultCwd = defaultCwd?.trim() ?? "";

  useEffect(() => {
    if (open) {
      setCwd(explicitDefaultCwd);
      setLocalError(null);
    }
  }, [explicitDefaultCwd, open]);

  useEffect(() => {
    if (!open || !loadPeerWorkspaces || selectedPeers.length === 0) {
      setLoadingWorkspaces(false);
      return;
    }
    const missing = selectedPeers.filter((peerId) => !Object.prototype.hasOwnProperty.call(peerWorkspacesById, peerId));
    if (missing.length === 0) {
      setLoadingWorkspaces(false);
      return;
    }
    const controller = new AbortController();
    setLoadingWorkspaces(true);
    void Promise.all(
      missing.map(async (peerId) => {
        try {
          const list = await loadPeerWorkspaces(peerId, controller.signal);
          return [peerId, list] as const;
        } catch {
          return [peerId, [] as string[]] as const;
        }
      }),
    ).then((results) => {
      if (controller.signal.aborted) return;
      setPeerWorkspacesById((prev) => {
        const next = { ...prev };
        for (const [peerId, list] of results) {
          next[peerId] = list;
        }
        return next;
      });
    }).finally(() => {
      if (!controller.signal.aborted) setLoadingWorkspaces(false);
    });
    return () => controller.abort();
  }, [loadPeerWorkspaces, open, peerWorkspacesById, selectedPeers]);

  // Strictly pull workspaces ONLY from selected software/peers.
  // When no peer is selected, show no peer workspaces (leave default unbound unless explicitly launched from a workspace group `+`).
  const workspaceCandidates = useMemo(() => {
    if (selectedPeers.length === 0) {
      return explicitDefaultCwd ? [explicitDefaultCwd] : [];
    }
    const selectedSet = new Set(selectedPeers);
    const peerSessions = sessions.filter((s) => selectedSet.has(s.peer_id));
    const fetchedPaths: string[] = [];
    for (const peerId of selectedPeers) {
      const list = peerWorkspacesById[peerId];
      if (list) fetchedPaths.push(...list);
    }
    const extras = explicitDefaultCwd
      ? [explicitDefaultCwd, ...fetchedPaths, ...workspaces]
      : [...fetchedPaths, ...workspaces];
    return collectWorkspaceCandidates(peerSessions, extras);
  }, [explicitDefaultCwd, peerWorkspacesById, selectedPeers, sessions, workspaces]);

  const selectablePeers = useMemo(() => {
    const needle = peerQuery.trim().toLocaleLowerCase();
    return peers
      .filter((peer) => peer.id.trim().toLocaleLowerCase() !== "human")
      .filter((peer) => {
        if (!needle) return true;
        return [peer.id, peer.display_name, ...(peer.aliases ?? [])]
          .some((val) => val.toLocaleLowerCase().includes(needle));
      });
  }, [peerQuery, peers]);

  const submittingNow = submitting || busy;
  const worktreeInvalid = worktreeEnabled && !worktreeName.trim();
  const blocked = !canSubmitWorktree(worktreeEnabled, worktreeModuleActive);
  const canCreate = selectedPeers.length > 0 && !blocked && !worktreeInvalid && !submittingNow;
  const blockedHint = (modMsg as typeof modMsg & { worktreeBlocked?: string }).worktreeBlocked;
  const displayError = blocked ? blockedHint ?? modMsg.gatingWorktreeHint : localError ?? error;
  const accessDenied = worktreeEnabled && displayError?.includes("(os error 5)");

  function togglePeer(peerId: string) {
    setLocalError(null);
    setSelectedPeers((current) => {
      const next = current.includes(peerId)
        ? current.filter((id) => id !== peerId)
        : [...current, peerId];
      if (next.length === 0 && !explicitDefaultCwd) {
        setCwd("");
      }
      return next;
    });
  }

  function resetForm() {
    setSelectedPeers([]);
    setPeerQuery("");
    setTitle("");
    setCwd("");
    setFirstMessage("");
    setWorktreeEnabled(false);
    setReuseArtifacts(defaultReuseWorktreeArtifacts());
    setWorktreeName("");
    setBranch("");
    setRepoRoot("");
    setDestination("");
    setLocalError(null);
  }

  async function submit() {
    if (submittingNow || blocked || !canSubmitWorktree(worktreeEnabled)) return;
    if (selectedPeers.length === 0) {
      setLocalError(messages.membersRequired);
      return;
    }
    if (worktreeInvalid) {
      setLocalError(messages.worktreeNameRequired);
      return;
    }
    const path = destination.trim();
    const normalized = path.replaceAll("\\", "/");
    if (worktreeEnabled && path && !normalized.startsWith("/") && !/^[a-z]:[/]/i.test(normalized)) {
      setLocalError(messages.worktreeAbsolutePath);
      return;
    }
    setSubmitting(true);
    setLocalError(null);
    try {
      await onCreateRoom({
        members: [...selectedPeers],
        ...(title.trim() ? { title: title.trim() } : {}),
        ...(firstMessage.trim() ? { first_message: firstMessage } : {}),
        ...(cwd.trim() ? { cwd: cwd.trim() } : {}),
        ...(worktreeEnabled
          ? {
              worktree: {
                name: worktreeName.trim(),
                ...(path ? { path } : {}),
                ...(branch.trim() ? { branch: branch.trim() } : {}),
                ...(repoRoot.trim() ? { repo_root: repoRoot.trim() } : {}),
                no_artifacts: !reuseArtifacts,
              },
            }
          : {}),
      });
      resetForm();
      onOpenChange(false);
    } catch (createError) {
      setLocalError(errorMessage(createError, messages.createError));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <DialogRoot
      open={open}
      onOpenChange={(next) => {
        if (!next && !submittingNow) resetForm();
        onOpenChange(next);
      }}
    >
      <DialogContent className="flex max-h-[92vh] max-w-lg flex-col overflow-hidden rounded-2xl border border-[var(--separator)] bg-[var(--overlay)] p-6 shadow-[var(--overlay-shadow)]">
        <DialogHeader>
          <DialogTitle className="text-base font-semibold">{messages.newRoom}</DialogTitle>
          <DialogDescription className="text-xs text-muted-foreground">
            {messages.newRoomDescription}
          </DialogDescription>
        </DialogHeader>

        <div className="flex min-h-0 flex-col gap-4 overflow-y-auto px-1 py-1 [&>*]:shrink-0">
          {/* Room Title */}
          <div className="flex flex-col gap-1.5">
            <label htmlFor={fieldId("title")} className="text-xs font-medium text-foreground">
              {messages.roomTitle}
            </label>
            <Input
              id={fieldId("title")}
              value={title}
              onChange={(event) => setTitle(event.currentTarget.value)}
              placeholder={messages.roomTitlePlaceholder}
              disabled={submittingNow}
              className="h-9 text-sm"
            />
          </div>

          {/* Initial Members Multi-select */}
          <div className="flex flex-col gap-1.5">
            <div className="flex items-center justify-between">
              <label htmlFor={fieldId("peer-search")} className="text-xs font-medium text-foreground">
                {messages.members}
              </label>
              {selectedPeers.length > 0 && (
                <span className="text-[11px] font-medium text-primary">
                  {selectedPeers.length}
                </span>
              )}
            </div>

            <div className="relative">
              <Search
                className="pointer-events-none absolute left-2.5 top-2.5 h-3.5 w-3.5 text-muted-foreground"
                aria-hidden="true"
              />
              <Input
                id={fieldId("peer-search")}
                value={peerQuery}
                onChange={(event) => setPeerQuery(event.currentTarget.value)}
                placeholder={messages.membersSearch}
                disabled={submittingNow}
                className="h-8 pl-8 text-xs"
              />
            </div>

            <ScrollArea className="max-h-36 rounded-xl bg-secondary/35 p-1">
              {selectablePeers.length === 0 ? (
                <div className="px-3 py-4 text-center text-xs text-muted-foreground">
                  {messages.noPeers}
                </div>
              ) : (
                <div className="flex flex-col gap-0.5">
                  {selectablePeers.map((peer) => {
                    const selected = selectedPeers.includes(peer.id);
                    return (
                      <button
                        key={peer.id}
                        type="button"
                        role="checkbox"
                        aria-checked={selected}
                        disabled={submittingNow}
                        onClick={() => togglePeer(peer.id)}
                        className={cn(
                          "flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left transition-colors",
                          selected
                            ? "bg-primary/12 text-foreground"
                            : "hover:bg-secondary/70 text-foreground/90",
                        )}
                      >
                        <span className="relative shrink-0">
                          <Avatar className="h-6 w-6">
                            <AvatarFallback className="bg-primary/15 text-[10px] font-semibold text-primary">
                              {peerInitials(peer)}
                            </AvatarFallback>
                          </Avatar>
                          <span
                            className={cn(
                              "absolute -bottom-0.5 -right-0.5 h-2 w-2 rounded-full ring-2 ring-background",
                              peer.busy ? "bg-amber-400" : peer.online ? "bg-emerald-500" : "bg-muted-foreground/40",
                            )}
                          />
                        </span>
                        <span className="flex min-w-0 flex-1 flex-col">
                          <span className="truncate text-xs font-medium leading-tight">
                            {peer.display_name || peer.id}
                          </span>
                          <span className="truncate text-[10px] text-muted-foreground">@{peer.id}</span>
                        </span>
                        <Chip variant="soft" color="default" size="sm" className="shrink-0 rounded-md px-1.5 py-0 text-[10px] text-muted-foreground">
                          <Chip.Label>{shortHarnessBadge(peer.harness_kind ?? peer.id)}</Chip.Label>
                        </Chip>
                        <span
                          className={cn(
                            "flex h-4 w-4 shrink-0 items-center justify-center rounded border",
                            selected
                              ? "border-primary bg-primary text-primary-foreground"
                              : "border-border bg-transparent",
                          )}
                        >
                          {selected && <Check className="h-3 w-3" aria-hidden="true" />}
                        </span>
                      </button>
                    );
                  })}
                </div>
              )}
            </ScrollArea>
          </div>

          {/* Workspace Picker (new rooms only) */}
          <div className="flex flex-col gap-1.5">
            <label htmlFor={fieldId("cwd")} className="flex items-center gap-1.5 text-xs font-medium text-foreground">
              <Folder className="h-3.5 w-3.5 text-muted-foreground" aria-hidden="true" />
              <span>{messages.workspace}</span>
            </label>
            <Input
              id={fieldId("cwd")}
              value={cwd}
              onChange={(event) => setCwd(event.currentTarget.value)}
              placeholder={messages.workspaceCustomPlaceholder}
              list={fieldId("workspaces")}
              disabled={submittingNow}
              className="h-9 font-mono text-xs"
            />
            <datalist id={fieldId("workspaces")}>
              {workspaceCandidates.map((candidate) => (
                <option key={candidate} value={candidate} />
              ))}
            </datalist>
            <div className="flex flex-wrap gap-1">
              <button
                type="button"
                onClick={() => setCwd("")}
                disabled={submittingNow}
                className={cn(
                  "rounded-md px-2 py-0.5 text-[11px] transition-colors",
                  !cwd.trim()
                    ? "bg-primary/12 font-medium text-primary"
                    : "bg-secondary/60 text-muted-foreground hover:text-foreground",
                )}
              >
                {messages.workspaceGeneral}
              </button>
              {workspaceCandidates.slice(0, 6).map((candidate) => {
                const active = cwd.trim() === candidate;
                return (
                  <button
                    key={candidate}
                    type="button"
                    title={candidate}
                    onClick={() => setCwd(candidate)}
                    disabled={submittingNow}
                    className={cn(
                      "max-w-[160px] truncate rounded-md px-2 py-0.5 text-[11px] transition-colors",
                      active
                        ? "bg-primary/12 font-medium text-primary"
                        : "bg-secondary/60 text-muted-foreground hover:text-foreground",
                    )}
                  >
                    {workspaceDisplayName(candidate)}
                  </button>
                );
              })}
            </div>
            {selectedPeers.length === 0 && workspaceCandidates.length === 0 && (
              <p className="text-[11px] text-muted-foreground">{messages.workspaceSelectPeerHint}</p>
            )}
            {selectedPeers.length > 0 && loadingWorkspaces && (
              <p className="text-[11px] text-muted-foreground">{messages.workspaceLoading}</p>
            )}
            {selectedPeers.length > 0 && !loadingWorkspaces && workspaceCandidates.length === 0 && (
              <p className="text-[11px] text-muted-foreground">{messages.workspaceNoneForPeers}</p>
            )}
          </div>

          {/* Optional Worktree Creation */}
          {worktreeModuleActive || worktreeEnabled ? (
            <>
              <div className="flex items-start justify-between gap-3 rounded-xl bg-secondary/40 px-3 py-2.5">
                <div className="flex min-w-0 flex-col gap-0.5">
                  <label
                    htmlFor={fieldId("worktree")}
                    className="flex items-center gap-1.5 text-xs font-medium text-foreground"
                  >
                    <GitBranch className="h-3.5 w-3.5 text-muted-foreground" aria-hidden="true" />
                    <span>{messages.worktreeToggle}</span>
                  </label>
                  <span className="text-[11px] text-muted-foreground">{messages.worktreeHint}</span>
                </div>
                <Switch
                  id={fieldId("worktree")}
                  checked={worktreeEnabled}
                  onCheckedChange={setWorktreeEnabled}
                  disabled={submittingNow}
                />
              </div>

              {worktreeEnabled && (
                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <div className="flex flex-col gap-1 sm:col-span-2">
                    <label htmlFor={fieldId("worktree-name")} className="text-xs font-medium text-foreground">
                      {messages.worktreeName}
                    </label>
                    <Input
                      id={fieldId("worktree-name")}
                      value={worktreeName}
                      onChange={(event) => {
                        setWorktreeName(event.currentTarget.value);
                        setLocalError(null);
                      }}
                      disabled={submittingNow}
                      aria-invalid={worktreeInvalid || undefined}
                      className="h-8 text-xs"
                    />
                  </div>
                  <div className="flex flex-col gap-1">
                    <label htmlFor={fieldId("branch")} className="text-xs font-medium text-foreground">
                      {messages.worktreeBranch}
                    </label>
                    <Input
                      id={fieldId("branch")}
                      value={branch}
                      onChange={(event) => setBranch(event.currentTarget.value)}
                      disabled={submittingNow}
                      className="h-8 font-mono text-xs"
                    />
                  </div>
                  <div className="flex flex-col gap-1">
                    <label htmlFor={fieldId("repo-root")} className="text-xs font-medium text-foreground">
                      {messages.worktreeRepoRoot}
                    </label>
                    <Input
                      id={fieldId("repo-root")}
                      value={repoRoot}
                      onChange={(event) => setRepoRoot(event.currentTarget.value)}
                      list={fieldId("workspaces")}
                      disabled={submittingNow}
                      className="h-8 font-mono text-xs"
                    />
                  </div>
                  <div className="flex flex-col gap-1 sm:col-span-2">
                    <label htmlFor={fieldId("destination")} className="text-xs font-medium text-foreground">
                      {messages.worktreeDestination}
                    </label>
                    <Input id={fieldId("destination")} value={destination}
                      onChange={event => setDestination(event.currentTarget.value)}
                      disabled={submittingNow} className="h-8 font-mono text-xs" />
                  </div>
                  <div className="flex items-start justify-between gap-3 rounded-lg bg-secondary/30 px-2.5 py-2 sm:col-span-2">
                    <div className="flex min-w-0 flex-col gap-0.5">
                      <label htmlFor={fieldId("reuse-artifacts")} className="text-xs font-medium text-foreground">
                        {messages.worktreeReuseArtifacts}
                      </label>
                      <span className="text-[11px] text-muted-foreground">
                        {defaultReuseWorktreeArtifacts()
                          ? messages.worktreeReuseArtifactsHintUnix
                          : messages.worktreeReuseArtifactsHintWindows}
                      </span>
                    </div>
                    <Switch
                      id={fieldId("reuse-artifacts")}
                      checked={reuseArtifacts}
                      onCheckedChange={setReuseArtifacts}
                      disabled={submittingNow}
                    />
                  </div>
                </div>
              )}
            </>
          ) : (
            <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border/70 bg-secondary/30 px-3 py-2 text-[11px] text-muted-foreground">
              <span className="inline-flex items-center gap-1.5">
                <GitBranch className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                <span>{modMsg.gatingWorktreeHint}</span>
              </span>
              <HeroButton
                type="button"
                variant="outline"
                size="sm"
                className="h-6 rounded-lg px-2 text-[11px]"
                onPress={() => {
                  onOpenChange(false);
                  openSettings("modules");
                }}
              >
                {modMsg.openModulesSettings}
              </HeroButton>
            </div>
          )}

          {/* Optional First Message */}
          <div className="flex flex-col gap-1.5">
            <label htmlFor={fieldId("first-message")} className="text-xs font-medium text-foreground">
              {messages.firstMessage}
            </label>
            <Textarea
              id={fieldId("first-message")}
              value={firstMessage}
              onChange={(event) => setFirstMessage(event.currentTarget.value)}
              placeholder={messages.firstMessagePlaceholder}
              disabled={submittingNow}
              rows={2}
              className="resize-none text-xs"
            />
          </div>

        </div>
          {displayError && (
            <div role="alert" className="max-h-[18vh] shrink-0 overflow-auto break-words rounded-lg bg-destructive/10 px-3 py-2 text-xs text-destructive">
              {accessDenied ? messages.worktreeAccessDenied : displayError}
              {accessDenied && <details className="mt-1 break-words">
                <summary className="cursor-pointer">{locale === "zh" ? "错误详情" : "Error details"}</summary>
                {displayError}
              </details>}
            </div>
          )}
        <DialogFooter className="shrink-0 gap-2">
          <HeroButton
            type="button"
            variant="ghost"
            onPress={() => onOpenChange(false)}
            isDisabled={submittingNow}
          >
            {messages.cancel}
          </HeroButton>
          <HeroButton
            type="button"
            variant="primary"
            isDisabled={!canCreate}
            onPress={() => void submit()}
            className="bg-gradient-to-br from-[#4f5ee8] to-[#7c5cf2] text-white hover:brightness-110 disabled:opacity-40"
          >
            {messages.createRoom}
          </HeroButton>
        </DialogFooter>
      </DialogContent>
    </DialogRoot>
  );
}
