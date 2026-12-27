import { useState } from "react";
import { UiTooltipProvider } from "../components/ui/Tooltip";
import { usePreferences } from "../PreferencesContext";
import { DesktopProvider } from "../runtime";
import flockLogoUrl from "../assets/flock-logo.png";
import { OverlayHost } from "./OverlayHost";
import { Sidebar } from "./Sidebar";
import { StatusBanners } from "./StatusBanners";
import { TitleBar } from "./TitleBar";
import { ViewHost } from "./ViewHost";
import { useSidebar } from "./shortcuts";
import type { ShellProps } from "./routes";
import styles from "./shell.module.css";

function Unlock({ model }: ShellProps) {
  const { t } = usePreferences();
  const [token, setToken] = useState("");
  return (
    <main className={styles.unlock}>
      <form className={`card ${styles.unlockForm}`} onSubmit={(event) => {
        event.preventDefault();
        if (!token.trim()) return;
        model.unlock(token.trim());
        setToken("");
      }}>
        <div className={styles.unlockTitle}>
          <img src={flockLogoUrl} alt="" width={30} height={30} draggable={false} />
          <div><strong>{t.app.webUnlockTitle}</strong><div>{t.app.webUnlockHint}</div></div>
        </div>
        <div>{t.app.webUnlockDesc}</div>
        <input type="password" className="input mono" autoFocus
          aria-label={t.app.webUnlockTitle} placeholder={t.app.webUnlockPlaceholder}
          value={token} onChange={(event) => setToken(event.target.value)} />
        <button type="submit" className="btn btn-primary" disabled={!token.trim()}>{t.app.webUnlockBtn}</button>
      </form>
    </main>
  );
}

function Frame({ model, workspace }: ShellProps & { workspace: boolean }) {
  const { collapsed, toggle } = useSidebar(workspace);
  const frame = workspace ? styles.workspace : `app-shell ${collapsed ? "sidebar-collapsed" : ""}`;
  return (
    <UiTooltipProvider>
      <div className={`${frame} ${model.isMacTauri ? "tauri-overlay" : ""}`} data-rail={collapsed}>
        <TitleBar model={model} workspace={workspace} collapsed={collapsed} toggle={toggle} />
        <div className={workspace ? styles.body : "app-body"}>
          <Sidebar model={model} workspace={workspace} collapsed={collapsed} />
          <div className="main-area">
            <StatusBanners model={model} />
            <ViewHost model={model} />
          </div>
        </div>
        <OverlayHost model={model} />
      </div>
    </UiTooltipProvider>
  );
}

export function AppShell({ model, workspace = false }: ShellProps & { workspace?: boolean }) {
  return (
    <DesktopProvider value={model.desktop}>
      {model.showWebUnlockCard ? <Unlock model={model} /> : <Frame model={model} workspace={workspace} />}
    </DesktopProvider>
  );
}
