import { useEffect, useMemo, useRef, useState } from "react";
import { Check, Loader2, Search } from "lucide-react";
import { Button as HeroButton, Chip } from "@heroui/react";
import { cn } from "@/lib/utils";
import { Avatar, AvatarFallback, AvatarImage } from "@/components/ui/avatar";
import {
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogRoot,
  DialogTitle,
} from "@/components/ui/Dialog";
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent,
  AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { PeerAvatar } from "@/components/ui/PeerIdentity";
import type {
  HarnessModelOption,
  PeerModelsResponse,
  PeerStatusSummary,
} from "@/types";
import type { OverviewMessages } from "./messages";

const DEFAULT_MODEL_SENTINEL = "__flock_default_model__";

export type PeerModelSelectStatus =
  | "ready"
  | "loading"
  | "unsupported"
  | "none";

export interface PeerModelSelectState {
  status: PeerModelSelectStatus;
  models: HarnessModelOption[];
  disabled: boolean;
}

export function resolvePeerModelSelectState(
  response: PeerModelsResponse | undefined,
  loading: boolean,
): PeerModelSelectState {
  if (response?.supports_model_override === false) {
    return { status: "unsupported", models: [], disabled: true };
  }
  const models = (response?.models ?? []).filter((model) => model.id.trim().length > 0);
  if (models.length > 0) {
    return { status: "ready", models, disabled: false };
  }
  if (loading && !response) {
    return { status: "loading", models: [], disabled: true };
  }
  return { status: "none", models: [], disabled: true };
}

export function normalizeParticipantSave(
  members: readonly string[],
  peerModels: Readonly<Record<string, string | undefined>>,
): {
  nextMembers: string[];
  nextPeerModels: Record<string, string>;
} {
  const seen = new Set<string>();
  const nextMembers: string[] = [];
  for (const raw of members) {
    const id = raw.trim();
    if (!id || id.toLowerCase() === "human" || seen.has(id)) continue;
    seen.add(id);
    nextMembers.push(id);
  }
  const nextPeerModels: Record<string, string> = {};
  for (const id of nextMembers) {
    const model = peerModels[id]?.trim();
    if (model) {
      nextPeerModels[id] = model;
    }
  }
  return { nextMembers, nextPeerModels };
}

interface DialogPeerItem {
  id: string;
  displayName: string;
  harnessKind?: PeerStatusSummary["harness_kind"];
  online: boolean;
  known: boolean;
}

export interface RoomParticipantsDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  peers: readonly PeerStatusSummary[];
  peerAvatars?: Readonly<Record<string, string>>;
  peerModelsById?: Readonly<Record<string, PeerModelsResponse | undefined>>;
  modelsLoading?: boolean;
  initialMembers: readonly string[];
  initialPeerModels?: Readonly<Record<string, string>>;
  labels: OverviewMessages;
  disabled?: boolean;
  onSave: (
    nextMembers: string[],
    nextPeerModels: Record<string, string>,
  ) => Promise<void>;
}

function getPeerFallbackText(peer: DialogPeerItem): string {
  const source = peer.displayName || peer.id;
  return source.replace(/^@/, "").slice(0, 2).toUpperCase() || "AI";
}

function getModelHint(
  state: PeerModelSelectState,
  labels: OverviewMessages,
): string | null {
  switch (state.status) {
    case "loading":
      return labels.participantsModelLoading;
    case "unsupported":
      return labels.participantsModelUnsupported;
    case "none":
      return labels.participantsModelNone;
    default:
      return null;
  }
}

export function ConfirmRemoval({ members, labels, onCancel, onConfirm }: {
  members: readonly string[];
  labels: OverviewMessages;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  return (
    <AlertDialog open onOpenChange={open => { if (!open) onCancel(); }}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{labels.participantsTitle}</AlertDialogTitle>
          <AlertDialogDescription className="max-h-48 overflow-auto break-words">
            {labels.confirmRemoval.replace("{members}", members.map(id => "@" + id).join(", "))}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{labels.cancel}</AlertDialogCancel>
          <AlertDialogAction onClick={onConfirm}>{labels.removeParticipant}</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

export function RoomParticipantsDialog({
  open,
  onOpenChange,
  peers,
  peerAvatars,
  peerModelsById,
  modelsLoading = false,
  initialMembers,
  initialPeerModels,
  labels,
  disabled = false,
  onSave,
}: RoomParticipantsDialogProps) {
  const [query, setQuery] = useState("");
  const [draftMembers, setDraftMembers] = useState<string[]>([]);
  const [draftModels, setDraftModels] = useState<Record<string, string>>({});
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState("");
  const [confirmRemoval, setConfirmRemoval] = useState(false);
  const wasOpenRef = useRef(false);

  useEffect(() => {
    if (open && !wasOpenRef.current) {
      const normalized = normalizeParticipantSave(
        initialMembers,
        initialPeerModels ?? {},
      );
      setConfirmRemoval(false);
      setQuery("");
      setDraftMembers(normalized.nextMembers);
      setDraftModels(normalized.nextPeerModels);
      setSaving(false);
      setSaveError("");
    }
    wasOpenRef.current = open;
  }, [open, initialMembers, initialPeerModels]);

  const peerItems = useMemo<DialogPeerItem[]>(() => {
    const map = new Map<string, DialogPeerItem>();
    for (const peer of peers) {
      const id = peer.id.trim();
      if (!id || id.toLowerCase() === "human" || map.has(id)) continue;
      map.set(id, {
        id,
        displayName: peer.display_name?.trim() || id,
        harnessKind: peer.harness_kind,
        online: Boolean(peer.online),
        known: true,
      });
    }
    for (const raw of initialMembers) {
      const id = raw.trim();
      if (!id || id.toLowerCase() === "human" || map.has(id)) continue;
      map.set(id, {
        id,
        displayName: id,
        online: false,
        known: false,
      });
    }
    return [...map.values()];
  }, [peers, initialMembers]);

  const selectedSet = useMemo(() => new Set(draftMembers), [draftMembers]);

  const filteredPeers = useMemo(() => {
    const needle = query.trim().toLowerCase();
    const list = needle
      ? peerItems.filter(
          (peer) =>
            peer.id.toLowerCase().includes(needle) ||
            peer.displayName.toLowerCase().includes(needle) ||
            (peer.harnessKind?.toLowerCase().includes(needle) ?? false),
        )
      : peerItems;
    return list;
  }, [peerItems, query]);

  const removed = initialMembers.filter(id => !selectedSet.has(id));

  const togglePeer = (peerId: string) => {
    if (disabled || saving) return;
    setDraftMembers((prev) => {
      if (prev.includes(peerId)) {
        if (prev.length <= 1) return prev;
        return prev.filter((id) => id !== peerId);
      }
      return [...prev, peerId];
    });
  };

  const handleModelChange = (peerId: string, value: string) => {
    setDraftModels((prev) => {
      if (!value || value === DEFAULT_MODEL_SENTINEL) {
        if (!(peerId in prev)) return prev;
        const next = { ...prev };
        delete next[peerId];
        return next;
      }
      return { ...prev, [peerId]: value };
    });
  };

  const handleSave = async () => {
    if (disabled || saving) return;
    const { nextMembers, nextPeerModels } = normalizeParticipantSave(
      draftMembers,
      draftModels,
    );
    if (nextMembers.length === 0) return;
    setSaving(true);
    setSaveError("");
    try {
      await onSave(nextMembers, nextPeerModels);
      onOpenChange(false);
    } catch (cause) {
      setSaveError(
        cause instanceof Error && cause.message
          ? cause.message
          : labels.actionFailed,
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <DialogRoot
      open={open}
      onOpenChange={(next) => {
        if (saving) return;
        onOpenChange(next);
      }}
    >
      <DialogContent
        className="flex max-h-[82vh] max-w-[520px] flex-col gap-0 overflow-hidden rounded-2xl border border-[var(--separator)] bg-[var(--overlay)] p-0 shadow-[var(--overlay-shadow)]"
        data-participants-dialog=""
      >
        <DialogHeader className="border-b border-border/70 px-5 pb-3.5 pt-5">
          <DialogTitle className="text-[15px]">
            {labels.participantsDialogTitle}
          </DialogTitle>
          <DialogDescription className="text-xs">
            {labels.participantsDialogDescription}
          </DialogDescription>
        </DialogHeader>

        <div className="flex flex-col gap-2.5 border-b border-border/60 px-5 py-3">
          <div className="relative">
            <Search
              className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground"
              aria-hidden="true"
            />
            <Input
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder={labels.participantsSearchPlaceholder}
              aria-label={labels.participantsSearchPlaceholder}
              disabled={saving}
              className="h-8 rounded-lg pl-8 text-xs"
            />
          </div>
          <div className="flex items-center justify-between gap-2 text-[11px] text-muted-foreground">
            <Chip
              variant="soft"
              color="accent"
              size="sm"
              className="rounded-full px-2 py-0.5 text-[10px] font-medium tabular-nums"
            >
              <Chip.Label>
                {labels.participantsSelectedCount.replace(
                  "{count}",
                  String(draftMembers.length),
                )}
              </Chip.Label>
            </Chip>
            {draftMembers.length <= 1 && (
              <span className="truncate text-[10px]">
                {labels.lastMemberHint}
              </span>
            )}
          </div>
        </div>

        <div
          data-participants-scroll=""
          className="min-h-0 max-h-[360px] flex-1 overflow-y-auto overscroll-contain"
        >
          <div className="flex flex-col gap-1 px-3 py-2.5">
            {filteredPeers.length === 0 ? (
              <p className="py-8 text-center text-xs text-muted-foreground">
                {labels.participantsEmptySearch}
              </p>
            ) : (
              filteredPeers.map((peer) => {
                const isSelected = selectedSet.has(peer.id);
                const isLastSelected = isSelected && draftMembers.length <= 1;
                const avatarUrl = peerAvatars?.[peer.id];
                const modelState = resolvePeerModelSelectState(
                  peerModelsById?.[peer.id],
                  modelsLoading,
                );
                const currentModel = draftModels[peer.id]?.trim() || "";
                const hasKnownSelectedOption =
                  !currentModel ||
                  modelState.models.some((model) => model.id === currentModel);
                const modelHint = getModelHint(modelState, labels);
                const selectValue =
                  currentModel && hasKnownSelectedOption
                    ? currentModel
                    : DEFAULT_MODEL_SENTINEL;

                return (
                  <div
                    key={peer.id}
                    data-participant-row={peer.id}
                    data-selected={isSelected ? "true" : "false"}
                    className={cn(
                      "flex flex-col gap-2 rounded-xl border px-3 py-2.5 transition-colors",
                      isSelected
                        ? "border-primary/35 bg-[var(--accent-soft)]"
                        : "border-transparent bg-transparent hover:bg-[var(--fill-hover)]",
                    )}
                  >
                    <div className="flex items-center gap-2.5">
                      <button
                        type="button"
                        role="checkbox"
                        aria-checked={isSelected}
                        aria-label={`${peer.displayName} (@${peer.id})`}
                        disabled={disabled || saving || isLastSelected}
                        onClick={() => togglePeer(peer.id)}
                        className={cn(
                          "flex h-4 w-4 shrink-0 items-center justify-center rounded-[5px] border transition-colors",
                          "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-1",
                          "disabled:cursor-not-allowed disabled:opacity-50",
                          isSelected
                            ? "border-primary bg-primary text-primary-foreground"
                            : "border-input bg-background hover:border-primary/60",
                        )}
                      >
                        {isSelected && (
                          <Check className="h-3 w-3 stroke-[2.5]" aria-hidden="true" />
                        )}
                      </button>

                      <button
                        type="button"
                        disabled={disabled || saving || isLastSelected}
                        onClick={() => togglePeer(peer.id)}
                        className="flex min-w-0 flex-1 items-center gap-2.5 text-left disabled:cursor-not-allowed"
                      >
                        <Avatar className="size-7 shrink-0 border border-border/60">
                          {avatarUrl ? (
                            <AvatarImage src={avatarUrl} alt={peer.displayName} />
                          ) : null}
                          <AvatarFallback className="bg-muted p-0 text-[10px]">
                            {peer.known ? (
                              <PeerAvatar
                                peerId={peer.id}
                                harnessKind={peer.harnessKind}
                                size={28}
                              />
                            ) : (
                              getPeerFallbackText(peer)
                            )}
                          </AvatarFallback>
                        </Avatar>

                        <div className="min-w-0 flex-1">
                          <div className="flex items-center gap-1.5">
                            <span className="truncate text-xs font-medium text-foreground">
                              {peer.displayName}
                            </span>
                            {!peer.online && (
                              <Chip
                                variant="tertiary"
                                color="default"
                                size="sm"
                                className="rounded-full px-1.5 py-0 text-[9px] font-normal text-muted-foreground"
                              >
                                <Chip.Label>{labels.participantsOfflineBadge}</Chip.Label>
                              </Chip>
                            )}
                          </div>
                          <div className="truncate text-[10px] text-muted-foreground">
                            @{peer.id}
                          </div>
                        </div>
                      </button>

                      {isSelected && (
                        <div className="flex shrink-0 flex-col items-end gap-1">
                          <Select
                            value={selectValue}
                            onValueChange={(value) =>
                              handleModelChange(peer.id, value)
                            }
                            disabled={disabled || saving || modelState.disabled}
                          >
                            <SelectTrigger
                              size="sm"
                              aria-label={labels.editMemberModelAria.replace(
                                "{peer}",
                                peer.id,
                              )}
                              title={modelHint ?? (currentModel || labels.defaultModelLabel)}
                              className="h-7 w-[156px] max-w-[156px] rounded-lg bg-background/90 px-2.5 text-[11px]"
                            >
                              <SelectValue
                                placeholder={labels.participantsModelPlaceholder}
                              >
                                {currentModel
                                  ? modelState.models.find((m) => m.id === currentModel)
                                      ?.label || currentModel
                                  : labels.defaultModelLabel}
                              </SelectValue>
                            </SelectTrigger>
                            <SelectContent>
                              <SelectItem
                                value={DEFAULT_MODEL_SENTINEL}
                                className="text-xs"
                              >
                                {labels.defaultModelLabel}
                              </SelectItem>
                              {modelState.models.map((model) => (
                                <SelectItem
                                  key={model.id}
                                  value={model.id}
                                  className="text-xs"
                                >
                                  {model.label?.trim() || model.id}
                                </SelectItem>
                              ))}
                            </SelectContent>
                          </Select>
                          {modelHint && (
                            <span className="max-w-[156px] truncate text-[10px] text-muted-foreground">
                              {modelHint}
                            </span>
                          )}
                        </div>
                      )}
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </div>

        {saveError && (
          <div className="px-5 pt-2">
            <p
              role="alert"
              className="rounded-lg bg-destructive/10 px-2.5 py-1.5 text-[11px] text-destructive break-words"
            >
              {saveError}
            </p>
          </div>
        )}

        <DialogFooter className="border-t border-[var(--separator)] px-5 py-3.5">
          <HeroButton
            type="button"
            variant="ghost"
            size="sm"
            isDisabled={saving}
            onPress={() => onOpenChange(false)}
            className="h-8 rounded-lg text-xs"
          >
            {labels.cancel}
          </HeroButton>
          <HeroButton
            type="button"
            variant="primary"
            size="sm"
            isDisabled={disabled || saving || draftMembers.length === 0}
            onPress={() => removed.length ? setConfirmRemoval(true) : void handleSave()}
            className="h-8 gap-1.5 rounded-lg px-4 text-xs"
          >
            {saving && <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />}
            {saving ? labels.participantsSaving : labels.participantsSave}
          </HeroButton>
        </DialogFooter>
        {confirmRemoval && (
          <ConfirmRemoval members={removed} labels={labels}
            onCancel={() => setConfirmRemoval(false)} onConfirm={() => void handleSave()} />
        )}
      </DialogContent>
    </DialogRoot>
  );
}
