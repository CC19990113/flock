import { type MouseEvent, type ReactNode } from "react";
import { Command, FolderGit2, Moon, PauseCircle, PlayCircle, Sun } from "lucide-react";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/Tooltip";
import { cn } from "@/lib/utils";
import { formatUptime } from "../api";
import { selectProgress } from "../features/sessiongraph";
import { useForeground } from "../features/sessiongraph/sync/model/foreground";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import flockLogoUrl from "../assets/flock-logo.png";
import { Queue } from "./Queue";
import type { ShellProps } from "./routes";
import { shellMessages } from "./shellMessages";

export const TITLEBAR_CENTER_ID = "flock-titlebar-center";
export const TITLEBAR_RIGHT_ID = "flock-titlebar-right";

export type TitleBarProps = ShellProps & {
  workspace?: boolean;
  collapsed?: boolean;
  toggle?: () => void;
  /** Optional ReactNode rendered in the center slot when `#flock-titlebar-center` has no portal children. */
  titleSlot?: ReactNode;
  /** Optional handler to open the global Command palette (⌘K). */
  onOpenCommand?: () => void;
  onOpenProjects?: () => void;
};

export function TitleBar({
  model,
  titleSlot,
  onOpenCommand,
  onOpenProjects,
}: TitleBarProps) {
  const {
    t,
    resolvedLocale,
    reducedMotion,
    resolvedTheme = "light",
    updatePreferences,
    setThemeWithTransition,
  } = usePreferences();
  const labels = shellMessages[resolvedLocale];
  const {
    health,
    online,
    paused,
    uptimeSecs,
    peersOnlineCount,
    visiblePeers,
    activeTab,
    rooms,
    selectedRoomId,
    isMacTauri,
    tauriEnv,
    sgRun,
    handleOpenWizard,
    handleTogglePause,
    togglingPause,
  } = model;

  const foreground = useForeground();
  const run = sgRun ?? { active: model.sgSyncing, progress: model.sgProgress };
  const sync = selectProgress(
    { syncing: run.active, progress: run.progress },
    { foreground: foreground && online, visible: true, reducedMotion }
  );
  const syncLabel =
    sync.value === null
      ? t.app.syncingPillTooltip
      : fmt(t.app.syncingPill, { pct: sync.value });
  const drag = tauriEnv ? "" : undefined;
  const connection = online
    ? paused
      ? t.app.daemonPaused
      : t.app.daemonOnline
    : t.app.daemonOffline;
  const peerCount = fmt(t.app.onlineCount, {
    online: peersOnlineCount,
    total: visiblePeers.length,
  });
  const daemonTooltip = online && health
    ? `${connection} · ${peerCount} · v${health.version} (${formatUptime(uptimeSecs)})`
    : `${connection} · ${peerCount}`;

  const activeRoom =
    activeTab === "rooms" && selectedRoomId
      ? rooms?.find((r) => r.id === selectedRoomId)
      : undefined;
  const fallbackTitle = activeRoom?.title?.trim() || t.app.tabs[activeTab].title;

  const isDark = resolvedTheme === "dark";
  const nextTheme = isDark ? "light" : "dark";
  const themeLabel = isDark ? labels.switchToLight : labels.switchToDark;

  const handleToggleTheme = (event: MouseEvent<HTMLButtonElement>) => {
    const rect = event.currentTarget.getBoundingClientRect?.();
    const origin = rect
      ? { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 }
      : undefined;
    if (typeof setThemeWithTransition === "function") {
      setThemeWithTransition(nextTheme, origin);
    } else {
      updatePreferences?.({ theme: nextTheme });
    }
  };

  const isApple =
    isMacTauri ||
    (typeof navigator !== "undefined" &&
      /Mac|iPhone|iPad|iPod/i.test(navigator.platform || navigator.userAgent));
  const cmdK = isApple ? "⌘K" : "Ctrl+K";

  return (
    <header
      data-slot="titlebar"
      data-tauri-drag-region={drag}
      className={cn(
        "relative z-20 flex h-[48px] shrink-0 items-center gap-3 border-b border-border/70 bg-sidebar pr-3.5 select-none",
        isMacTauri ? "pl-[82px]" : "pl-4"
      )}
    >
      {/* Left: macOS traffic-light clearance + compact Flock mark & version */}
      <div
        className="flex shrink-0 items-center gap-2"
        data-tauri-drag-region={drag}
      >
        <img
          src={flockLogoUrl}
          alt=""
          width={20}
          height={20}
          draggable={false}
          data-tauri-drag-region={drag}
          className="size-5 rounded-md"
        />
        <span
          className="text-[13px] font-semibold tracking-tight text-foreground"
          data-tauri-drag-region={drag}
        >
          Flock
        </span>
        {health?.version && (
          <span
            className="hidden font-mono text-[10.5px] text-muted-foreground sm:inline"
            data-tauri-drag-region={drag}
          >
            v{health.version}
          </span>
        )}
      </div>

      {/* Center: portal target `#flock-titlebar-center` or `titleSlot` prop */}
      <div
        className="relative flex min-w-0 flex-1 items-center justify-center px-2"
        data-tauri-drag-region={drag}
      >
        <div
          id={TITLEBAR_CENTER_ID}
          className="peer flex min-w-0 max-w-full items-center justify-center gap-2 empty:hidden"
        />
        <div
          className="flex min-w-0 max-w-full items-center justify-center gap-2 peer-[:not(:empty)]:hidden"
          data-tauri-drag-region={drag}
        >
          {titleSlot ?? (
            <span
              role="heading"
              aria-level={1}
              data-tauri-drag-region={drag}
              className="truncate text-[13px] font-medium text-foreground/95"
            >
              {fallbackTitle}
            </span>
          )}
        </div>
      </div>

      {/* Right: `#flock-titlebar-right` portal slot + low-key flockd pill & rounded HeroUI controls */}
      <div className="flex shrink-0 items-center gap-1.5">
        <div
          id={TITLEBAR_RIGHT_ID}
          className="flex items-center gap-1 empty:hidden"
        />

        {sync.running && (
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                className="sync-pill"
                aria-label={syncLabel}
                onClick={handleOpenWizard}
              >
                {sync.animate && (
                  <span className="sync-pill-dot" aria-hidden="true" />
                )}
                {syncLabel}
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">
              {t.app.syncingPillTooltip}
            </TooltipContent>
          </Tooltip>
        )}

        {onOpenProjects && (
          <button type="button" onClick={onOpenProjects}
            aria-label={resolvedLocale === "zh-CN" ? "打开项目中心" : "Open projects"}
            title={resolvedLocale === "zh-CN" ? "项目中心" : "Projects"}
            className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-lg px-2 text-xs font-medium text-muted-foreground hover:bg-secondary hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring">
            <FolderGit2 className="size-4" aria-hidden />
            <span className="hidden sm:inline">{resolvedLocale === "zh-CN" ? "项目" : "Projects"}</span>
          </button>
        )}
        <Queue model={model} />

        {onOpenCommand && (
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                aria-label={resolvedLocale === "zh-CN" ? `命令面板 (${cmdK})` : `Command palette (${cmdK})`}
                onClick={onOpenCommand}
                className="inline-flex h-7 cursor-pointer items-center gap-1 rounded-full border border-border/70 bg-card px-2.5 text-[11px] font-medium text-muted-foreground shadow-[var(--field-shadow)] transition-colors hover:bg-[var(--surface-hover)] hover:text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
              >
                {isApple ? (
                  <>
                    <Command className="size-3" aria-hidden="true" />
                    <span className="font-mono text-[10px] leading-none">K</span>
                  </>
                ) : (
                  <span className="font-mono text-[10px] leading-none">Ctrl+K</span>
                )}
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">
              {resolvedLocale === "zh-CN" ? `命令面板 ${cmdK}` : `Command ${cmdK}`}
            </TooltipContent>
          </Tooltip>
        )}

        <Tooltip>
          <TooltipTrigger asChild>
            <button
              type="button"
              aria-label={paused ? t.app.resumeDeliveries : t.app.pauseDeliveries}
              disabled={!online || togglingPause}
              onClick={() => void handleTogglePause()}
              className={cn(
                "inline-flex size-7 cursor-pointer items-center justify-center rounded-full transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-45",
                paused
                  ? "bg-amber-500/12 text-amber-500 hover:bg-amber-500/20"
                  : "text-muted-foreground hover:bg-[var(--default-hover)] hover:text-foreground"
              )}
            >
              {paused ? (
                <PlayCircle className="size-3.5" />
              ) : (
                <PauseCircle className="size-3.5" />
              )}
            </button>
          </TooltipTrigger>
          <TooltipContent side="bottom">
            {paused ? labels.resume : labels.pause}
          </TooltipContent>
        </Tooltip>

        <Tooltip>
          <TooltipTrigger asChild>
            <button
              type="button"
              aria-label={themeLabel}
              onClick={handleToggleTheme}
              className="inline-flex size-7 cursor-pointer items-center justify-center rounded-full text-muted-foreground transition-colors hover:bg-[var(--default-hover)] hover:text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              {isDark ? (
                <Sun className="size-3.5" />
              ) : (
                <Moon className="size-3.5" />
              )}
            </button>
          </TooltipTrigger>
          <TooltipContent side="bottom">{themeLabel}</TooltipContent>
        </Tooltip>

        <Tooltip>
          <TooltipTrigger asChild>
            <span
              role="status"
              aria-label={daemonTooltip}
              className="inline-flex h-7 items-center gap-1.5 rounded-full bg-[var(--default-soft)] px-2.5 text-[11px] text-muted-foreground"
            >
              <span
                className={cn(
                  "size-2 rounded-full transition-colors",
                  online
                    ? paused
                      ? "bg-amber-400 shadow-[0_0_8px_rgba(251,191,36,0.55)]"
                      : "bg-emerald-400 shadow-[0_0_8px_rgba(52,211,153,0.55)]"
                    : "bg-red-400"
                )}
              />
              <span className="hidden font-mono text-[10.5px] md:inline">
                flockd
              </span>
            </span>
          </TooltipTrigger>
          <TooltipContent side="bottom">{daemonTooltip}</TooltipContent>
        </Tooltip>
      </div>
    </header>
  );
}
