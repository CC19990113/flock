import { useState, type MouseEvent } from "react";
import { BookOpen, Compass, Ellipsis, Moon, PanelLeftClose, PanelLeftOpen, PauseCircle, PlayCircle, Sun } from "lucide-react";
import { Popover } from "radix-ui";
import { UiTooltip } from "../components/ui/Tooltip";
import { formatUptime } from "../api";
import { selectProgress } from "../features/sessiongraph";
import { useForeground } from "../features/sessiongraph/sync/model/foreground";
import { fmt } from "../i18n";
import { handleExternalLinkClick } from "../lib/externalUrl";
import { usePreferences } from "../PreferencesContext";
import flockLogoUrl from "../assets/flock-logo.png";
import { LegacyBarNav } from "./Sidebar";
import { Queue } from "./Queue";
import type { ShellProps } from "./routes";
import { shellMessages } from "./shellMessages";
import styles from "./shell.module.css";

type TitleProps = ShellProps & { workspace: boolean; collapsed: boolean; toggle: () => void };

export function TitleBar({ model, workspace, collapsed, toggle }: TitleProps) {
  const {
    t,
    resolvedLocale,
    reducedMotion,
    resolvedTheme = "light",
    updatePreferences,
    setThemeWithTransition,
  } = usePreferences();
  const labels = shellMessages[resolvedLocale];
  const [more, setMore] = useState(false);
  const { health, online, paused, uptimeSecs, peersOnlineCount, visiblePeers, activeTab,
    isMacTauri, tauriEnv, sgRun, handleOpenWizard, setOnboardingOpen,
    handleTogglePause, togglingPause, handleOpenExternalUrl } = model;
  const foreground = useForeground();
  const run = sgRun ?? { active: model.sgSyncing, progress: model.sgProgress };
  const sync = selectProgress({ syncing: run.active, progress: run.progress }, {
    foreground: foreground && online, visible: true, reducedMotion,
  });
  const syncLabel = sync.value === null
    ? t.app.syncingPillTooltip
    : fmt(t.app.syncingPill, { pct: sync.value });
  const drag = tauriEnv ? "" : undefined;
  const meta = t.app.tabs[activeTab];
  const toggleName = collapsed ? t.app.expandSidebar : t.app.collapseSidebar;
  const connection = online ? paused ? t.app.daemonPaused : t.app.daemonOnline : t.app.daemonOffline;
  const peerCount = fmt(t.app.onlineCount, { online: peersOnlineCount, total: visiblePeers.length });
  const docsUrl = resolvedLocale === "zh-CN"
    ? "https://cc19990113.github.io/flock/docs/"
    : "https://cc19990113.github.io/flock/docs/en/";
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
  const handleDocsClick = (event: MouseEvent<HTMLAnchorElement>) => {
    handleExternalLinkClick(event, docsUrl, handleOpenExternalUrl);
  };
  const docsLink = (
    <UiTooltip content={labels.docsTitle} side="bottom">
      <a
        className={workspace ? styles.docsLink : "btn btn-sm"}
        href={docsUrl}
        target="_blank"
        rel="noopener noreferrer"
        aria-label={labels.docsTitle}
        onClick={handleDocsClick}
      >
        <BookOpen size={14} aria-hidden />
        <span className={workspace ? styles.docsLinkLabel : undefined}>{labels.docs}</span>
      </a>
    </UiTooltip>
  );
  const themeToggle = (
    <UiTooltip content={themeLabel} side="bottom">
      <button
        type="button"
        className={workspace ? styles.themeToggle : "sidebar-toggle-btn"}
        aria-label={themeLabel}
        onClick={handleToggleTheme}
      >
        {isDark ? <Sun size={15} aria-hidden /> : <Moon size={15} aria-hidden />}
      </button>
    </UiTooltip>
  );
  const guide = (
    <button className={workspace ? styles.menuAction : "btn btn-sm"} type="button"
      onClick={() => { setMore(false); setOnboardingOpen(true); }}>
      <Compass size={15} aria-hidden />{t.app.onboardingBtn}
    </button>
  );
  return (
    <header className={workspace ? styles.titleBar : "topbar"} data-tauri-drag-region={drag}>
      <div className={workspace ? styles.brand : "topbar-brand-slot"} data-tauri-drag-region={drag}>
        <UiTooltip side="bottom" content={`${toggleName} (${isMacTauri ? "⌘B" : "Ctrl+B"})`}>
          <button type="button" className={workspace ? styles.icon : "sidebar-toggle-btn"}
            aria-label={toggleName} aria-expanded={!collapsed} onClick={toggle}>
            {collapsed ? <PanelLeftOpen size={17} /> : <PanelLeftClose size={17} />}
          </button>
        </UiTooltip>
        <div className="brand" data-tauri-drag-region={drag}>
          <div className="brand-mark" aria-hidden data-tauri-drag-region={drag}>
            <img src={flockLogoUrl} alt="" className="brand-mark-img" draggable={false} data-tauri-drag-region={drag} />
          </div>
          {(!collapsed || workspace) && (
            <div className="brand-text" data-tauri-drag-region={drag}>
              <div className={workspace ? styles.brandRow : undefined} data-tauri-drag-region={drag}>
                <div className="brand-title" data-tauri-drag-region={drag}>Flock</div>
                {workspace && health?.version && (
                  <span className={styles.versionPill} data-tauri-drag-region={drag}>
                    v{health.version}
                  </span>
                )}
              </div>
              {!workspace && <div className="brand-sub" data-tauri-drag-region={drag}>
                {health?.version ? `v${health.version}` : t.app.brandFallbackSub}
              </div>}
            </div>
          )}
        </div>
      </div>
      {!workspace && !collapsed && <span className="topbar-divider" aria-hidden />}
      {!workspace && collapsed ? <LegacyBarNav model={model} /> : (
        <div className={workspace ? styles.heading : "topbar-left"} data-tauri-drag-region={drag}>
          <span role="heading" aria-level={1} className="topbar-title" data-tauri-drag-region={drag}>
            {meta.title}
          </span>
          {!workspace && <span className="topbar-sub" data-tauri-drag-region={drag}>{meta.subtitle}</span>}
        </div>
      )}
      <div className={workspace ? styles.controls : "topbar-right"}>
        {sync.running && (
          <UiTooltip content={t.app.syncingPillTooltip} side="bottom">
            <button type="button" className="sync-pill" aria-label={syncLabel} onClick={handleOpenWizard}>
              {sync.animate && <span className="sync-pill-dot" aria-hidden="true" />}{syncLabel}
            </button>
          </UiTooltip>
        )}
        <span className="metric-pill" title={workspace ? peerCount : connection}>
          <span className={`dot ${workspace ? online ? paused ? "amber" : "green" : "red" : peersOnlineCount > 0 ? "green" : "gray"}`} />
          {workspace ? connection : peerCount}
        </span>
        <Queue model={model} />
        {docsLink}
        {themeToggle}
        {!workspace && guide}
        <UiTooltip content={t.app.killSwitchTooltip} side="bottom">
          <button type="button" className={`btn btn-sm btn-kill ${paused ? "paused" : ""}`}
            disabled={!online || togglingPause} onClick={() => void handleTogglePause()}>
            {paused ? <PlayCircle size={14} /> : <PauseCircle size={14} />}
            {workspace ? paused ? labels.resume : labels.pause : paused ? t.app.resumeDeliveries : t.app.pauseDeliveries}
          </button>
        </UiTooltip>
        {workspace && (
          <Popover.Root open={more} onOpenChange={setMore}>
            <Popover.Trigger asChild>
              <button type="button" className={styles.icon} aria-label={labels.more}><Ellipsis size={18} /></button>
            </Popover.Trigger>
            <Popover.Portal>
              <Popover.Content className={styles.menu} aria-label={labels.more} align="end" sideOffset={8}>
                <strong>{peerCount}</strong>
                {health && <span>Flock v{health.version}</span>}
                {online && health && <span>{fmt(t.app.daemonMeta, { pid: health.pid, uptime: formatUptime(uptimeSecs) })}</span>}
                {guide}
              </Popover.Content>
            </Popover.Portal>
          </Popover.Root>
        )}
      </div>
    </header>
  );
}
