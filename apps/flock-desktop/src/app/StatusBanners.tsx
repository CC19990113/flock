import { Moon, RefreshCw, ShieldAlert, Sun, WifiOff } from "lucide-react";
import { getHttpUrl, initDaemonUrls } from "../api";
import { usePreferences } from "../PreferencesContext";
import { readMessages } from "./messages";
import type { ShellProps } from "./routes";

export function StatusBanners({ model }: ShellProps) {
  const { t, resolvedLocale } = usePreferences();
  const readLabels = readMessages[resolvedLocale];
  const { online, authSyncing, reconnecting, failedReads, refreshAll, refreshHarnesses,
    paused, sleeping, sleepBusy, handleTogglePause, togglingPause } = model;
  return (
    <>
      {!online && (
        <div className={`banner ${authSyncing ? "paused" : "offline"}`} role="status">
          <div className="banner-left">
            {authSyncing ? <ShieldAlert size={15} /> : <WifiOff size={15} />}
            {authSyncing ? (
              <span>
                <strong>{t.app.authSyncTitle}</strong> — {t.app.authSyncDesc}
              </span>
            ) : (
              <span>
                <strong>
                  {reconnecting ? t.app.connectingTitle : t.app.offlineTitle}
                </strong>{" "}
                — {t.app.offlineDescBefore}{" "}
                <span className="mono">{getHttpUrl()}</span>.{" "}
                {t.app.offlineDescMiddle}{" "}
                <span className="mono">flock daemon</span>{" "}
                {t.app.offlineDescAfter}
              </span>
            )}
          </div>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => void initDaemonUrls().then(() => refreshAll())}
          >
            <RefreshCw size={12} />
            {t.app.retry}
          </button>
        </div>
      )}

      {online && failedReads.length > 0 && (
        <div className="banner offline" role="status">
          <span>{readLabels.stale} {failedReads.map((key) => readLabels[key]).join(" · ")}</span>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => {
              if (failedReads.includes("harnesses")) void refreshHarnesses(false);
              void refreshAll();
            }}
          >
            <RefreshCw size={12} />
            {t.app.retry}
          </button>
        </div>
      )}

      {online && sleeping && (
        <div className="banner paused" role="status">
          <div className="banner-left">
            <Moon size={15} />
            <span>{t.settings.powerBannerText}</span>
          </div>
          <button
            type="button"
            className="btn btn-sm btn-primary"
            disabled={sleepBusy}
              onClick={model.onWakeDaemon}
          >
            <Sun size={12} />
            {t.settings.powerWakeNow}
          </button>
        </div>
      )}

      {online && paused && (
        <div className="banner paused" role="status">
          <div className="banner-left">
            <ShieldAlert size={15} />
            <span>
              <strong>{t.app.killSwitchBannerTitle}</strong>{" "}
              {t.app.killSwitchBannerDesc}
            </span>
          </div>
          <button
            type="button"
            className="btn btn-sm"
            disabled={togglingPause} onClick={() => void handleTogglePause()}
          >
            {t.app.resumeNow}
          </button>
        </div>
      )}
    </>
  );
}
