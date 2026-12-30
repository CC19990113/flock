import { useEffect, useState } from "react";
import {
  AlertTriangle,
  Brain,
  CheckCircle2,
  Database,
  Download,
  GitBranch,
  Globe,
  Loader2,
  Package,
  RefreshCw,
  Terminal,
  Trash2,
  type LucideIcon,
} from "lucide-react";
import { cn } from "@/lib/utils";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/Switch";
import { ConfirmDialog } from "@/components/ui";
import { usePreferences } from "../../PreferencesContext";
import { fmt } from "../../i18n";
import type {
  ModuleActionRequest,
  ModuleId,
  ModuleStatusSnapshot,
} from "../../types";

const MODULE_ICONS: Record<ModuleId, LucideIcon> = {
  worktree: GitBranch,
  memory: Brain,
  iroh: Globe,
};

export interface ModulesPageProps {
  online: boolean;
  modules: ModuleStatusSnapshot[] | null;
  loading: boolean;
  error: string | null;
  actionErrors?: Partial<Record<ModuleId, string>>;
  busyById: Partial<Record<ModuleId, string>>;
  onRefresh: () => Promise<void> | void;
  onInstall: (id: ModuleId, body?: ModuleActionRequest) => Promise<void>;
  onUpdate: (id: ModuleId, body?: ModuleActionRequest) => Promise<void>;
  onUninstall: (id: ModuleId) => Promise<void>;
  onToggleEnabled: (id: ModuleId, enabled: boolean) => Promise<void>;
}

export function ModulesPage({
  online,
  modules,
  loading,
  error,
  actionErrors = {},
  busyById,
  onRefresh,
  onInstall,
  onUpdate,
  onUninstall,
  onToggleEnabled,
}: ModulesPageProps) {
  const { t } = usePreferences();
  const m: typeof t.modules & { externallyManaged?: string } = t.modules;
  const [confirmUninstall, setConfirmUninstall] =
    useState<ModuleStatusSnapshot | null>(null);

  const list = modules ?? [];
  const selected = list.find(item => item.id === confirmUninstall?.id);
  const canUninstall = online && !error && selected?.installed &&
    !selected.installing && !busyById[selected.id] &&
    selected.install_source === confirmUninstall?.install_source &&
    (selected.install_source === "npm" || selected.install_source === "release");
  useEffect(() => {
    if (!canUninstall) setConfirmUninstall(null);
  }, [canUninstall]);
  const installedCount = list.filter((item) => item.installed).length;
  const runningCount = list.filter((item) => item.running).length;

  return (
    <div className="mx-auto flex w-full max-w-4xl flex-col gap-5 p-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
          {list.length > 0 && (
            <span className="font-medium text-foreground">
              {fmt(m.summary, {
                installed: installedCount,
                total: list.length,
                running: runningCount,
              })}
            </span>
          )}
        </div>
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={!online || loading}
          onClick={() => void onRefresh()}
        >
          <RefreshCw
            className={cn("size-3.5", loading && "animate-spin")}
            aria-hidden="true"
          />
          <span>{m.refresh}</span>
        </Button>
      </div>

      {!online && (
        <div
          role="status"
          className="flex items-center gap-2 rounded-xl border border-border bg-secondary/50 px-4 py-3 text-xs text-muted-foreground"
        >
          <AlertTriangle className="size-4 shrink-0" aria-hidden="true" />
          <span>{m.offline}</span>
        </div>
      )}

      {error && (
        <div
          role="alert"
          className="flex items-center gap-2 rounded-xl border border-destructive/30 bg-destructive/10 px-4 py-3 text-xs text-destructive"
        >
          <AlertTriangle className="size-4 shrink-0" aria-hidden="true" />
          <span className="min-w-0 flex-1 break-words">{error}</span>
        </div>
      )}

      {Object.entries(actionErrors).map(([id, message]) => message && (
        <div key={id} role="alert" className="break-words text-xs text-destructive">
          {id}: {fmt(m.actionError, { error: message })}
        </div>
      ))}

      {online && loading && list.length === 0 && (
        <div
          role="status"
          className="flex items-center gap-2 rounded-xl border border-border bg-card px-4 py-8 text-xs text-muted-foreground"
        >
          <Loader2 className="size-4 animate-spin" aria-hidden="true" />
          <span>{m.loading}</span>
        </div>
      )}

      {online && !loading && !error && list.length === 0 && (
        <div className="rounded-xl border border-border bg-card px-4 py-8 text-center text-xs text-muted-foreground">
          {m.empty}
        </div>
      )}

      <div className="grid grid-cols-1 gap-4">
        {list.map((mod) => {
          const Icon = MODULE_ICONS[mod.id] ?? Package;
          const busyAction = busyById[mod.id];
          const isBusy = Boolean(busyAction) || mod.installing;
          const progress = mod.install_progress ?? 0;
          const external = mod.install_source === "path" || mod.install_source === "custom";

          return (
            <section
              key={mod.id}
              data-module-card={mod.id}
              className="flex flex-col gap-3.5 rounded-xl border border-border bg-card p-5 shadow-xs transition-colors"
            >
              {/* Card Header */}
              <div className="flex items-start justify-between gap-4">
                <div className="flex min-w-0 items-start gap-3">
                  <div className="flex size-10 shrink-0 items-center justify-center rounded-lg bg-secondary text-foreground">
                    <Icon className="size-5" aria-hidden="true" />
                  </div>
                  <div className="min-w-0 space-y-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <h2 className="text-sm font-semibold tracking-tight text-foreground">
                        {mod.descriptor.display_name}
                      </h2>
                      <Badge
                        variant={mod.installed ? "success" : "secondary"}
                      >
                        {mod.installed ? m.installed : m.notInstalled}
                      </Badge>
                      {mod.installed && (
                        <Badge
                          variant={mod.running ? "default" : "outline"}
                        >
                          {mod.running ? m.running : m.stopped}
                        </Badge>
                      )}
                      {mod.descriptor.standalone_capable && (
                        <Badge variant="outline">{m.standalone}</Badge>
                      )}
                      {mod.install_source && (
                        <Badge variant="secondary" className="font-mono">
                          {mod.install_source}
                        </Badge>
                      )}
                      {mod.version && (
                        <Badge variant="outline" className="font-mono">
                          v{mod.version}
                        </Badge>
                      )}
                      {external && <Badge variant="outline">{m.externallyManaged ?? "Externally managed"}</Badge>}
                      {!external && mod.update_available && (
                        <Badge variant="warning" className="font-mono">
                          {fmt(m.updateAvailable, {
                            version: mod.latest_version ?? "latest",
                          })}
                        </Badge>
                      )}
                    </div>
                    <p className="text-xs leading-relaxed text-muted-foreground">
                      {mod.descriptor.description}
                    </p>
                  </div>
                </div>

                <div className="flex shrink-0 items-center gap-2 pt-0.5">
                  <span className="hidden text-[11px] text-muted-foreground sm:inline">
                    {mod.enabled ? m.enabled : m.disabled}
                  </span>
                  <Switch
                    id={`module-toggle-${mod.id}`}
                    checked={mod.enabled}
                    disabled={!online || !mod.installed || isBusy}
                    aria-label={`${mod.descriptor.display_name} ${
                      mod.enabled ? m.disabled : m.enabled
                    }`}
                    onCheckedChange={(checked) =>
                      void onToggleEnabled(mod.id, checked)
                    }
                  />
                </div>
              </div>

              {/* Metadata chips */}
              <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-[11px] text-muted-foreground">
                <span className="inline-flex items-center gap-1 font-mono">
                  <Package className="size-3" aria-hidden="true" />
                  {mod.descriptor.npm_package}
                </span>
                {mod.descriptor.cli_aliases.length > 0 && (
                  <span className="inline-flex items-center gap-1">
                    <Terminal className="size-3" aria-hidden="true" />
                    <span>{m.cliAliases}:</span>
                    <code className="rounded bg-secondary px-1 py-0.5 font-mono text-foreground">
                      {mod.descriptor.cli_aliases.join(", ")}
                    </code>
                  </span>
                )}
                {mod.descriptor.dependencies.length > 0 && (
                  <span className="inline-flex flex-wrap items-center gap-1">
                    <span>{m.dependencies}:</span>
                    {mod.descriptor.dependencies.map((dep) => (
                      <Badge key={dep} variant="secondary" className="text-[10px]">
                        {dep}
                      </Badge>
                    ))}
                  </span>
                )}
                {mod.descriptor.mcp_tools.length > 0 && (
                  <span className="inline-flex flex-wrap items-center gap-1">
                    <span>{m.mcpTools}:</span>
                    {mod.descriptor.mcp_tools.map((tool) => (
                      <code
                        key={tool}
                        className="rounded bg-secondary px-1 py-0.5 font-mono text-foreground"
                      >
                        {tool}
                      </code>
                    ))}
                  </span>
                )}
                {mod.running && mod.port != null && (
                  <span className="font-mono">
                    {m.port}: {mod.port}
                  </span>
                )}
              </div>

              {/* Existing Data Banner */}
              {!external && mod.existing_data_detected && !mod.installed && (
                <div
                  role="status"
                  className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3.5 py-2.5 text-xs text-amber-900 dark:text-amber-200"
                >
                  <div className="flex min-w-0 items-center gap-2">
                    <Database className="size-4 shrink-0" aria-hidden="true" />
                    <div className="min-w-0">
                      <div className="font-medium">
                        {fmt(m.existingDataTitle, {
                          count: mod.existing_data_count ?? 0,
                        })}
                      </div>
                      <div className="text-[11px] opacity-85">
                        {fmt(m.existingDataDesc, {
                          name: mod.descriptor.display_name,
                        })}
                      </div>
                    </div>
                  </div>
                  <Button
                    type="button"
                    size="sm"
                    disabled={!online || isBusy}
                    onClick={() => void onInstall(mod.id, { source: "npm" })}
                  >
                    <Download className="size-3.5" aria-hidden="true" />
                    <span>{m.installNow}</span>
                  </Button>
                </div>
              )}

              {/* Install Progress */}
              {mod.installing && (
                <div className="space-y-1.5" role="status">
                  <div className="flex items-center justify-between text-[11px] text-muted-foreground">
                    <span className="inline-flex items-center gap-1.5">
                      <Loader2 className="size-3 animate-spin" aria-hidden="true" />
                      {fmt(m.installing, { progress })}
                    </span>
                    <span className="font-mono">{progress}%</span>
                  </div>
                  <div className="h-1.5 w-full overflow-hidden rounded-full bg-secondary">
                    <div
                      className="h-full rounded-full bg-primary transition-all duration-300"
                      style={{ width: `${Math.min(100, Math.max(0, progress))}%` }}
                    />
                  </div>
                </div>
              )}

              {/* Error banner */}
              {mod.last_error && (
                <div
                  role="alert"
                  className="flex items-start gap-2 rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-2 text-xs text-destructive"
                >
                  <AlertTriangle
                    className="mt-0.5 size-3.5 shrink-0"
                    aria-hidden="true"
                  />
                  <span className="min-w-0 break-words">{mod.last_error}</span>
                </div>
              )}

              {/* Action Footer */}
              <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border/70 pt-3">
                <code className="truncate font-mono text-[11px] text-muted-foreground">
                  {fmt(m.cliHint, { id: mod.id })}
                </code>
                <div className="flex flex-wrap items-center gap-2">
                  {external ? null : !mod.installed ? (
                    <>
                      <Button
                        type="button"
                        size="sm"
                        disabled={!online || isBusy}
                        onClick={() =>
                          void onInstall(mod.id, { source: "npm" })
                        }
                      >
                        {busyAction === "install" || mod.installing ? (
                          <Loader2
                            className="size-3.5 animate-spin"
                            aria-hidden="true"
                          />
                        ) : (
                          <Download className="size-3.5" aria-hidden="true" />
                        )}
                        <span>{m.install}</span>
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        disabled={!online || isBusy}
                        onClick={() =>
                          void onInstall(mod.id, { source: "release" })
                        }
                      >
                        <span>{m.installRelease}</span>
                      </Button>
                    </>
                  ) : (
                    <>
                      <Button
                        type="button"
                        size="sm"
                        variant={mod.update_available ? "default" : "outline"}
                        disabled={!online || isBusy}
                        onClick={() =>
                          void onUpdate(
                            mod.id,
                            mod.install_source === "release"
                              ? { source: "release" }
                              : { source: "npm" }
                          )
                        }
                      >
                        {busyAction === "update" ? (
                          <Loader2
                            className="size-3.5 animate-spin"
                            aria-hidden="true"
                          />
                        ) : mod.update_available ? (
                          <Download className="size-3.5" aria-hidden="true" />
                        ) : (
                          <CheckCircle2 className="size-3.5" aria-hidden="true" />
                        )}
                        <span>{m.update}</span>
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                        disabled={!online || isBusy || loading || !!error ||
                          (mod.install_source !== "npm" && mod.install_source !== "release")}
                        onClick={() => setConfirmUninstall(mod)}
                      >
                        {busyAction === "uninstall" ? (
                          <Loader2
                            className="size-3.5 animate-spin"
                            aria-hidden="true"
                          />
                        ) : (
                          <Trash2 className="size-3.5" aria-hidden="true" />
                        )}
                        <span>{m.uninstall}</span>
                      </Button>
                    </>
                  )}
                </div>
              </div>
            </section>
          );
        })}
      </div>

      <ConfirmDialog
        open={!!canUninstall}
        onOpenChange={(open) => {
          if (!open) setConfirmUninstall(null);
        }}
        title={
          confirmUninstall
            ? fmt(m.uninstallConfirmTitle, {
                name: confirmUninstall.descriptor.display_name,
              })
            : ""
        }
        description={
          confirmUninstall
            ? fmt(m.uninstallConfirmDesc, {
                name: confirmUninstall.descriptor.display_name,
              })
            : ""
        }
        confirmLabel={m.uninstall}
        cancelLabel={m.cancel}
        onConfirm={async () => {
          if (!canUninstall || !selected) return;
          const id = selected.id;
          setConfirmUninstall(null);
          await onUninstall(id);
        }}
      />
    </div>
  );
}
