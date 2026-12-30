import { Moon, RefreshCw, ShieldAlert, Sun, WifiOff } from "lucide-react";
import { getHttpUrl, initDaemonUrls } from "../api";
import { Button } from "@/components/ui/button";
import { usePreferences } from "../PreferencesContext";
import { readMessages } from "./messages";
import type { ShellProps } from "./routes";

const BANNER_BASE =
  "flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-4 py-2 text-xs";
const BANNER_OFFLINE =
  "border-red-500/25 bg-red-500/10 text-red-700 dark:text-red-200";
const BANNER_PAUSED =
  "border-amber-500/25 bg-amber-500/10 text-amber-800 dark:text-amber-200";

export function StatusBanners({ model }: ShellProps) {
  const { t, resolvedLocale } = usePreferences();
  const readLabels = readMessages[resolvedLocale];
  const { online, authSyncing, reconnecting, failedReads, refreshAll, refreshHarnesses,
    paused, sleeping, sleepBusy, handleTogglePause, togglingPause } = model;
  return (
    <>
      {!online && (
        <div className={`${BANNER_BASE} ${authSyncing ? BANNER_PAUSED : BANNER_OFFLINE}`} role="status">
          <div className="flex min-w-0 items-center gap-2">
            {authSyncing ? <ShieldAlert size={15} className="shrink-0" /> : <WifiOff size={15} className="shrink-0" />}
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
                <span className="font-mono">{getHttpUrl()}</span>.{" "}
                {t.app.offlineDescMiddle}{" "}
                <span className="font-mono">flock daemon</span>{" "}
                {t.app.offlineDescAfter}
              </span>
            )}
          </div>
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="h-7 gap-1.5 text-xs"
            onClick={() => void initDaemonUrls().then(() => refreshAll())}
          >
            <RefreshCw size={12} />
            {t.app.retry}
          </Button>
        </div>
      )}

      {online && failedReads.length > 0 && (
        <div className={`${BANNER_BASE} ${BANNER_OFFLINE}`} role="status">
          <span>{readLabels.stale} {failedReads.map((key) => readLabels[key]).join(" · ")}</span>
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="h-7 gap-1.5 text-xs"
            onClick={() => {
              if (failedReads.includes("harnesses")) void refreshHarnesses(false);
              void refreshAll();
            }}
          >
            <RefreshCw size={12} />
            {t.app.retry}
          </Button>
        </div>
      )}

      {online && sleeping && (
        <div className={`${BANNER_BASE} ${BANNER_PAUSED}`} role="status">
          <div className="flex min-w-0 items-center gap-2">
            <Moon size={15} className="shrink-0" />
            <span>{t.settings.powerBannerText}</span>
          </div>
          <Button
            type="button"
            size="sm"
            className="h-7 gap-1.5 text-xs"
            disabled={sleepBusy}
            onClick={model.onWakeDaemon}
          >
            <Sun size={12} />
            {t.settings.powerWakeNow}
          </Button>
        </div>
      )}

      {online && paused && (
        <div className={`${BANNER_BASE} ${BANNER_PAUSED}`} role="status">
          <div className="flex min-w-0 items-center gap-2">
            <ShieldAlert size={15} className="shrink-0" />
            <span>
              <strong>{t.app.killSwitchBannerTitle}</strong>{" "}
              {t.app.killSwitchBannerDesc}
            </span>
          </div>
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="h-7 text-xs"
            disabled={togglingPause}
            onClick={() => void handleTogglePause()}
          >
            {t.app.resumeNow}
          </Button>
        </div>
      )}
    </>
  );
}
