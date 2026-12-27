import { fmt } from "../i18n";
import { formatUptime } from "../api";
import { UiTooltip } from "../components/ui/Tooltip";
import { usePreferences } from "../PreferencesContext";
import { groups, navigation, type ShellProps } from "./routes";
import { shellMessages } from "./shellMessages";
import styles from "./shell.module.css";

type Item = typeof navigation[number];
type NavProps = ShellProps & { item: Item; variant: "bar" | "legacy" | "wide" | "rail" };

function DestinationButton({ model, item, variant }: NavProps) {
  const { t } = usePreferences();
  const { tab, icon: Icon } = item;
  const label = t.app.tabs[tab].nav;
  const value = item.badge?.(model);
  const hasBadge = value != null && (value !== 0 || tab === "roster");
  const active = model.activeTab === tab;
  const bar = variant === "bar";
  const rail = variant === "rail";
  const legacy = variant === "legacy";
  const className = bar ? "topbar-nav-item" : legacy ? "nav-item" : styles.entry;
  const button = (
    <button
      type="button"
      className={`${className} ${active ? "active" : ""} ${legacy && active ? styles.legacyActive : ""}`}
      aria-current={active ? "page" : undefined}
      aria-label={hasBadge ? `${label} · ${value}` : label}
      aria-controls="desktop-content"
      onClick={() => model.navigate({ tab })}
    >
      <span className={legacy ? "nav-item-left" : styles.caption}>
        <Icon size={bar ? 14 : rail ? 19 : 16} aria-hidden />
        <span className={bar ? "topbar-nav-label" : rail ? styles.sr : styles.label}>{label}</span>
      </span>
      {hasBadge && (
        <span aria-hidden className={bar || legacy ? "nav-badge" : styles.badge}>
          {rail && typeof value === "string" ? "↑" :
            rail && typeof value === "number" && value > 99 ? "99+" : value}
        </span>
      )}
    </button>
  );
  return rail || bar ? (
    <UiTooltip side={bar ? "bottom" : "right"} content={hasBadge ? `${label} · ${value}` : label}>
      {button}
    </UiTooltip>
  ) : button;
}

export function LegacyBarNav({ model }: ShellProps) {
  const { t } = usePreferences();
  return (
    <nav className="topbar-nav" aria-label={t.app.navConsole}>
      {navigation.map((item) => <DestinationButton key={item.tab} item={item} variant="bar" model={model} />)}
    </nav>
  );
}

export function Sidebar({ model, workspace, collapsed }: ShellProps & { workspace: boolean; collapsed: boolean }) {
  const { t, resolvedLocale } = usePreferences();
  const labels = shellMessages[resolvedLocale];
  const { online, paused, health, uptimeSecs } = model;
  if (!workspace) {
    return (
      <aside className="sidebar" aria-hidden={collapsed} inert={collapsed}>
        <div className="sidebar-inner">
          <div className="nav-section-label">{t.app.navConsole}</div>
          <nav className="nav-list" aria-label={t.app.navConsole}>
            {navigation.filter((item) => item.tab !== "settings").map((item) =>
              <DestinationButton key={item.tab} item={item} variant="legacy" model={model} />
            )}
          </nav>
          <div className="sidebar-footer">
            <div className="sidebar-footer-divider" />
            <div className="daemon-meta">
              <div className="daemon-status-row">
                <span className={`dot ${online ? paused ? "amber" : "green" : "red"}`} />
                {online ? paused ? t.app.daemonPaused : t.app.daemonOnline : t.app.daemonOffline}
              </div>
              {online && health && (
                <div className="mono">{fmt(t.app.daemonMeta, { pid: health.pid, uptime: formatUptime(uptimeSecs) })}</div>
              )}
            </div>
            {navigation.filter((item) => item.tab === "settings").map((item) =>
              <DestinationButton key={item.tab} item={item} variant="legacy" model={model} />
            )}
          </div>
        </div>
      </aside>
    );
  }
  return (
    <aside className={styles.sidebar} data-rail={collapsed}>
      <nav aria-label={t.app.navConsole}>
        {groups.map((group) => (
          <div key={group} className={styles.group} role="group" aria-label={labels[group]}>
            <div aria-hidden className={collapsed ? styles.sr : styles.section}>{labels[group]}</div>
            {navigation.filter((item) => item.group === group).map((item) =>
              <DestinationButton key={item.tab} item={item} variant={collapsed ? "rail" : "wide"} model={model} />
            )}
          </div>
        ))}
      </nav>
    </aside>
  );
}
