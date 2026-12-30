import React, { useMemo, useState } from "react";
import {
  AlertTriangle,
  FileCode2,
  FolderSearch,
  Link2,
  Lock,
  RotateCcw,
  Search,
  Sparkles,
  Trash2,
  X,
} from "lucide-react";
import { formatDateTime } from "../api";
import {
  formatSourceHarnessLabel,
  isExternalSourceHarness,
  selectAssetRows,
} from "../features/assets/catalog/view";
import { catalogMessages } from "../features/assets/catalog/view/messages";
import {
  SkillsWorkspace,
  type SkillCatalogProps,
} from "../features/skills/SkillsWorkspace";
import {
  adoptSkill,
  editSkill,
  switchPeer,
} from "../features/skills/model/changes";
import { getHarnessMeta, getHarnessShortLabel } from "../harnesses";
import { fmt, type Messages } from "../i18n";
import { cn } from "@/lib/utils";
import { usePreferences } from "../PreferencesContext";
import { ASSET_PEERS, type ManagedSkill } from "../types";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardFooter,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Separator } from "@/components/ui/separator";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/Tooltip";
import { PeerAvatar } from "./ui/PeerIdentity";

interface SkillsViewProps {
  online: boolean;
  peerAvatars?: Record<string, string>;
}

type FilterMode = "all" | "managed" | "unmanaged";

function shortHash(hash: string): string {
  if (!hash) return "—";
  return hash.length > 10 ? hash.slice(0, 10) : hash;
}

export const SkillsView: React.FC<SkillsViewProps> = (props) => (
  <SkillsWorkspace
    {...props}
    className="mx-auto flex w-full max-w-5xl flex-1 flex-col gap-5 px-5 py-5 sm:px-6"
    Catalog={SkillsCatalogView}
  />
);

/**
 * Authorization pill matrix for Skills.
 * Active pills are strictly distinguished by primary highlight + aria-pressed="true"
 * (never a checkmark icon). Inactive pills stay in a low-saturation ghost style.
 */
function SkillPeerMatrix({
  t,
  enabledPeers,
  peerAvatars,
  disabled,
  onToggle,
}: {
  t: Messages;
  enabledPeers: string[];
  peerAvatars?: Record<string, string>;
  disabled: boolean;
  onToggle: (peerId: string) => void;
}) {
  return (
    <div
      className="flex flex-wrap gap-1.5"
      role="group"
      aria-label={t.skills.peerAccessLabel}
    >
      {ASSET_PEERS.map((peerId) => {
        const meta = getHarnessMeta(peerId);
        const label = getHarnessShortLabel(t, peerId);
        const active = enabledPeers.includes(peerId);
        const avatarUrl = peerAvatars?.[peerId] ?? peerAvatars?.[meta.target];
        return (
          <button
            key={peerId}
            type="button"
            disabled={disabled}
            aria-pressed={active}
            onClick={() => onToggle(peerId)}
            className={cn(
              "inline-flex h-7 items-center gap-1.5 rounded-full border px-2.5 text-xs font-medium transition-colors outline-none select-none cursor-pointer",
              "focus-visible:ring-2 focus-visible:ring-ring/50",
              "disabled:cursor-not-allowed disabled:opacity-50",
              active
                ? "border-primary/80 bg-primary text-primary-foreground shadow-xs hover:bg-primary-hover"
                : "border-border bg-transparent text-muted-foreground hover:border-primary/35 hover:bg-secondary/70 hover:text-foreground"
            )}
          >
            <span
              className="inline-flex shrink-0 items-center justify-center overflow-hidden rounded-full"
              aria-hidden="true"
            >
              <PeerAvatar
                peerId={peerId}
                harnessKind={meta.kind}
                avatarUrl={avatarUrl}
                size={15}
              />
            </span>
            <span className="truncate">{label}</span>
          </button>
        );
      })}
    </div>
  );
}

function SkillsCatalogView({
  overview,
  disabled,
  open,
  peerAvatars,
}: SkillCatalogProps) {
  const { resolvedLocale: locale, t } = usePreferences();
  const zh = locale === "zh-CN";
  const cm = catalogMessages[locale];
  const { managed, discovered } = overview;
  const [query, setQuery] = useState("");
  const [filterMode, setFilterMode] = useState<FilterMode>("all");

  const rows = useMemo(
    () => selectAssetRows({ kind: "skill", overview }, { query, status: filterMode }),
    [overview, query, filterMode]
  );
  const filteredManaged = useMemo(
    () =>
      rows.flatMap((row) =>
        row.kind === "skill" && row.managed ? [row.data] : []
      ),
    [rows]
  );
  const filteredDiscovered = useMemo(
    () =>
      rows.flatMap((row) =>
        row.kind === "skill" && !row.managed ? [row.data] : []
      ),
    [rows]
  );

  const showManagedSection = filterMode !== "unmanaged";
  const showDiscoveredSection = filterMode !== "managed";
  const hasActiveFilter = query.trim().length > 0 || filterMode !== "all";

  const clearFilters = () => {
    setQuery("");
    setFilterMode("all");
  };

  const renderManagedBadges = (sk: ManagedSkill) => {
    const fileLabel =
      sk.file_count === 1
        ? fmt(t.skills.fileCountSingular, { count: sk.file_count })
        : fmt(t.skills.fileCount, { count: sk.file_count });
    return (
      <div className="flex flex-wrap items-center gap-1.5">
        <Badge
          variant="outline"
          className="border-primary/25 bg-primary/10 text-primary dark:text-indigo-300"
        >
          {fileLabel}
        </Badge>
        {sk.stashed_harnesses.length > 0 && (
          <Badge variant="outline" className="text-muted-foreground">
            {fmt(t.skills.stashedBadge, { count: sk.stashed_harnesses.length })}
          </Badge>
        )}
      </div>
    );
  };

  return (
    <div className="space-y-6">
      {/* Filter segments + Search */}
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <div
          className="inline-flex w-fit items-center gap-1 rounded-lg border border-border bg-secondary/50 p-1"
          role="group"
          aria-label={t.skills.headerTitle}
        >
          {(
            [
              ["all", t.skills.filterAll, managed.length + discovered.length],
              ["managed", t.skills.filterManaged, managed.length],
              ["unmanaged", t.skills.filterUnmanaged, discovered.length],
            ] as const
          ).map(([status, label, count]) => {
            const active = filterMode === status;
            return (
              <button
                key={status}
                type="button"
                aria-pressed={active}
                onClick={() => setFilterMode(status)}
                className={cn(
                  "cursor-pointer rounded-md px-2.5 py-1 text-xs font-medium tabular-nums transition-colors outline-none",
                  "focus-visible:ring-2 focus-visible:ring-ring/50",
                  active
                    ? "bg-card text-foreground shadow-xs"
                    : "text-muted-foreground hover:text-foreground"
                )}
              >
                {fmt(label, { count })}
              </button>
            );
          })}
        </div>

        <div className="relative w-full sm:w-72">
          <Search
            className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
            aria-hidden="true"
          />
          <Input
            type="search"
            value={query}
            aria-label={t.skills.searchPlaceholder}
            placeholder={t.skills.searchPlaceholder}
            onChange={(event) => setQuery(event.target.value)}
            className="h-8 bg-card pl-8 pr-8 text-xs"
          />
          {query && (
            <button
              type="button"
              aria-label={cm.clear}
              onClick={() => setQuery("")}
              className="absolute top-1/2 right-2 -translate-y-1/2 cursor-pointer rounded p-0.5 text-muted-foreground hover:text-foreground"
            >
              <X className="size-3.5" aria-hidden="true" />
            </button>
          )}
        </div>
      </div>

      {/* Section 1: Managed Skills Library */}
      {showManagedSection && (
        <section className="space-y-3">
          <div className="flex items-center gap-2 text-xs font-semibold text-foreground">
            <Sparkles className="size-3.5 text-muted-foreground" aria-hidden="true" />
            <span>
              {fmt(t.skills.managedHeading, { count: filteredManaged.length })}
            </span>
          </div>

          {filteredManaged.length === 0 ? (
            <Card className="border-dashed bg-card/60">
              <CardContent className="flex flex-col items-center justify-center gap-2 py-10 text-center">
                <Sparkles className="size-6 text-muted-foreground/60" aria-hidden="true" />
                <div className="text-sm font-medium text-foreground">
                  {hasActiveFilter ? cm.noMatch : t.skills.managedEmptyTitle}
                </div>
                <p className="max-w-md text-xs text-muted-foreground">
                  {hasActiveFilter
                    ? zh
                      ? "没有匹配的已托管技能，试试调整关键词或清除筛选。"
                      : "No managed skills match your current search or filter."
                    : t.skills.managedEmptyDesc}
                </p>
                {hasActiveFilter && (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={clearFilters}
                    className="mt-1"
                  >
                    {cm.clear}
                  </Button>
                )}
              </CardContent>
            </Card>
          ) : (
            <div className="grid grid-cols-1 gap-4 xl:grid-cols-2">
              {filteredManaged.map((sk) => (
                <Card key={sk.id} className="bg-card">
                  <CardHeader className="gap-2 pb-3">
                    <div className="flex flex-wrap items-start justify-between gap-2">
                      <div className="min-w-0 space-y-0.5">
                        <CardTitle className="truncate text-sm">
                          {sk.name || sk.id}
                        </CardTitle>
                        {sk.name && sk.name !== sk.id && (
                          <code className="block truncate font-mono text-[11px] text-muted-foreground">
                            {sk.id}
                          </code>
                        )}
                      </div>
                      {renderManagedBadges(sk)}
                    </div>
                  </CardHeader>

                  <CardContent className="flex flex-1 flex-col gap-3.5 pb-3">
                    {(sk.source_origin || sk.updated_at > 0) && (
                      <div className="space-y-1">
                        {sk.source_origin && (
                          <div className="rounded-lg bg-muted/60 px-3 py-2">
                            <code className="block break-all font-mono text-[11px] text-muted-foreground">
                              {fmt(t.skills.sourceOriginLabel, {
                                origin: sk.source_origin,
                              })}
                            </code>
                          </div>
                        )}
                        {sk.updated_at > 0 && (
                          <div className="text-[11px] text-muted-foreground">
                            {formatDateTime(sk.updated_at, locale)}
                          </div>
                        )}
                      </div>
                    )}

                    <Separator />

                    <div className="space-y-2">
                      <span className="block text-[11px] font-medium text-muted-foreground">
                        {t.skills.peerAccessLabel}
                      </span>
                      <SkillPeerMatrix
                        t={t}
                        enabledPeers={sk.enabled_peers}
                        peerAvatars={peerAvatars}
                        disabled={disabled}
                        onToggle={(peerId) => open(switchPeer(sk, peerId))}
                      />
                    </div>
                  </CardContent>

                  <CardFooter className="mt-auto justify-end gap-2 py-2.5">
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={disabled}
                      onClick={() => open(editSkill(sk))}
                    >
                      <FileCode2 className="size-3.5" aria-hidden="true" />
                      {t.skills.editSkillMd}
                    </Button>
                    {sk.stashed_harnesses.length > 0 && (
                      <Button
                        variant="outline"
                        size="sm"
                        disabled={disabled}
                        onClick={() => open({ kind: "rollback", id: sk.id })}
                      >
                        <RotateCcw className="size-3.5" aria-hidden="true" />
                        {t.skills.rollback}
                      </Button>
                    )}
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={disabled}
                      onClick={() => open({ kind: "delete", id: sk.id })}
                      className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                    >
                      <Trash2 className="size-3.5" aria-hidden="true" />
                      {t.skills.deleteBtn}
                    </Button>
                  </CardFooter>
                </Card>
              ))}
            </div>
          )}
        </section>
      )}

      {/* Section 2: Discovered Unmanaged Skills */}
      {showDiscoveredSection && (
        <section className="space-y-3">
          <div className="flex items-center gap-2 text-xs font-semibold text-foreground">
            <Search className="size-3.5 text-muted-foreground" aria-hidden="true" />
            <span>
              {fmt(t.skills.discoveredHeading, {
                count: filteredDiscovered.length,
              })}
            </span>
          </div>

          {filteredDiscovered.length === 0 ? (
            <Card className="border-dashed bg-card/60">
              <CardContent className="flex flex-col items-center justify-center gap-2 py-8 text-center">
                <Search className="size-5 text-muted-foreground/60" aria-hidden="true" />
                <div className="text-sm font-medium text-foreground">
                  {hasActiveFilter ? cm.noMatch : t.skills.discoveredEmptyTitle}
                </div>
                <p className="max-w-md text-xs text-muted-foreground">
                  {hasActiveFilter
                    ? zh
                      ? "没有匹配的待接管技能。"
                      : "No discovered skills match your current search or filter."
                    : t.skills.discoveredEmptyDesc}
                </p>
                {hasActiveFilter && (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={clearFilters}
                    className="mt-1"
                  >
                    {cm.clear}
                  </Button>
                )}
              </CardContent>
            </Card>
          ) : (
            <div className="grid grid-cols-1 gap-4 xl:grid-cols-2">
              {filteredDiscovered.map((group) => (
                <Card key={group.id} className="bg-card">
                  <CardHeader className="gap-2 pb-3">
                    <div className="flex flex-wrap items-start justify-between gap-2">
                      <CardTitle className="truncate font-mono text-sm">
                        {group.id}
                      </CardTitle>
                      <div className="flex flex-wrap items-center gap-1.5">
                        {group.has_conflict && (
                          <Badge variant="warning">
                            <AlertTriangle className="size-3" aria-hidden="true" />
                            {t.skills.conflictBadge}
                          </Badge>
                        )}
                        {group.locked && (
                          <Tooltip>
                            <TooltipTrigger asChild>
                              <Badge variant="outline" className="text-muted-foreground">
                                <Lock className="size-3" aria-hidden="true" />
                                {t.skills.lockedBadge}
                              </Badge>
                            </TooltipTrigger>
                            {group.lock_reason && (
                              <TooltipContent side="top">
                                {group.lock_reason}
                              </TooltipContent>
                            )}
                          </Tooltip>
                        )}
                      </div>
                    </div>
                    {group.locked && group.lock_reason && (
                      <p className="text-xs text-muted-foreground">
                        {group.lock_reason}
                      </p>
                    )}
                  </CardHeader>

                  <CardContent className="flex flex-1 flex-col gap-3 pb-3">
                    <div className="divide-y divide-border rounded-lg bg-muted/45">
                      {group.instances.map((inst, idx) => {
                        const meta = getHarnessMeta(inst.harness);
                        const fileLabel =
                          inst.file_count === 1
                            ? fmt(t.skills.fileCountSingular, {
                                count: inst.file_count,
                              })
                            : fmt(t.skills.fileCount, {
                                count: inst.file_count,
                              });
                        return (
                          <div
                            key={`${inst.harness}-${inst.path}-${idx}`}
                            className="space-y-1 px-3 py-2.5"
                          >
                            <div className="flex flex-wrap items-center justify-between gap-2">
                              <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                                {isExternalSourceHarness(inst.harness) ? (
                                  <FolderSearch
                                    className="size-4 shrink-0 text-primary"
                                    aria-hidden="true"
                                  />
                                ) : (
                                  <span
                                    className="inline-flex shrink-0 items-center justify-center overflow-hidden rounded-full"
                                    aria-hidden="true"
                                  >
                                    <PeerAvatar
                                      peerId={inst.harness}
                                      harnessKind={meta.kind}
                                      avatarUrl={peerAvatars?.[meta.defaultPeerId]}
                                      size={18}
                                    />
                                  </span>
                                )}
                                <span className="text-xs font-medium text-foreground">
                                  {formatSourceHarnessLabel(t, inst.harness)}
                                </span>
                                <Badge
                                  variant="outline"
                                  className="border-primary/25 bg-primary/10 text-primary dark:text-indigo-300"
                                >
                                  {fileLabel}
                                </Badge>
                                <Badge variant="secondary" className="font-mono">
                                  {fmt(t.skills.hashLabel, {
                                    hash: shortHash(inst.content_hash),
                                  })}
                                </Badge>
                              </div>

                              <div className="flex max-w-full flex-wrap items-center gap-1">
                                {inst.is_symlink && inst.symlink_target && (
                                  <Tooltip>
                                    <TooltipTrigger asChild>
                                      <Badge
                                        variant="outline"
                                        className="max-w-[200px] truncate border-teal-500/25 bg-teal-500/10 font-mono text-teal-700 dark:text-teal-300"
                                      >
                                        <Link2 className="size-2.5 shrink-0" aria-hidden="true" />
                                        <span className="truncate">
                                          {fmt(t.skills.symlinkBadge, {
                                            target: inst.symlink_target,
                                          })}
                                        </span>
                                      </Badge>
                                    </TooltipTrigger>
                                    <TooltipContent side="top">
                                      {inst.symlink_target}
                                    </TooltipContent>
                                  </Tooltip>
                                )}
                                {!inst.takeover_supported && (
                                  <Badge variant="secondary">
                                    {t.skills.readOnlyBadge}
                                  </Badge>
                                )}
                                {inst.locked && (
                                  <Tooltip>
                                    <TooltipTrigger asChild>
                                      <Badge variant="outline">
                                        <Lock className="size-2.5" aria-hidden="true" />
                                        {t.skills.lockedBadge}
                                      </Badge>
                                    </TooltipTrigger>
                                    {inst.lock_reason && (
                                      <TooltipContent side="top">
                                        {inst.lock_reason}
                                      </TooltipContent>
                                    )}
                                  </Tooltip>
                                )}
                              </div>
                            </div>
                            <code className="block break-all font-mono text-[11px] text-muted-foreground">
                              {inst.path}
                            </code>
                          </div>
                        );
                      })}
                    </div>

                    {group.diff_summary.length > 0 && (
                      <div
                        className={cn(
                          "space-y-0.5 rounded-lg px-3 py-2 font-mono text-[11px]",
                          group.has_conflict
                            ? "bg-amber-500/10 text-amber-800 dark:text-amber-300"
                            : "bg-muted/60 text-muted-foreground"
                        )}
                      >
                        {group.diff_summary.map((line, i) => (
                          <div key={i} className="break-words">
                            {line}
                          </div>
                        ))}
                      </div>
                    )}
                  </CardContent>

                  <CardFooter className="mt-auto justify-end py-2.5">
                    <Button
                      size="sm"
                      disabled={
                        disabled || group.locked || !group.instances.length
                      }
                      onClick={() => open(adoptSkill(group))}
                    >
                      <Sparkles className="size-3.5" aria-hidden="true" />
                      {t.skills.adoptBtn}
                    </Button>
                  </CardFooter>
                </Card>
              ))}
            </div>
          )}
        </section>
      )}
    </div>
  );
}
