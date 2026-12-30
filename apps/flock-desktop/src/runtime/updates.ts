import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { isTauriEnv } from "../api";
import { reportFailure } from "./diagnostics";
import { fmt, type Messages } from "../i18n";
import type { Navigate } from "../contracts/desktop";
import type { PostUpdateSyncResult, UpdateCheckResult, UpdateProgressPayload } from "../types";

interface UpdateOptions {
  online: boolean;
  navigate: Navigate;
  refreshHarnesses: (notifyNew: boolean) => Promise<void>;
  refreshFederation: () => Promise<void>;
  t: Messages;
}

export function useUpdates({ t, online, navigate, refreshHarnesses, refreshFederation }: UpdateOptions) {
  const tRef = useRef(t);
  tRef.current = t;
  const [updateInfo, setUpdateInfo] = useState<UpdateCheckResult | null>(null);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [installingUpdate, setInstallingUpdate] = useState(false);
  const [updateProgress, setUpdateProgress] = useState<UpdateProgressPayload | null>(null);
  const [updateError, setUpdateError] = useState<string | null>(null);
  const notifiedUpdateVersionRef = useRef<string | null>(null);
  const postUpdateSyncTriggeredRef = useRef(false);
  const updateInfoRef = useRef<UpdateCheckResult | null>(null);
  updateInfoRef.current = updateInfo;
  const installingUpdateRef = useRef(false);

  const handleInstallUpdate = useCallback(async (overrideInfo?: UpdateCheckResult) => {
    if (installingUpdateRef.current) return;
    const target = overrideInfo ?? updateInfoRef.current;
    if (!isTauriEnv() || !target?.downloadUrl || !target?.assetName) return;
    installingUpdateRef.current = true;
    setInstallingUpdate(true);
    setUpdateError(null);
    setUpdateProgress({
      stage: "downloading",
      downloadedBytes: 0,
      totalBytes: target.assetSize ?? null,
      percent: 0,
      message: "Preparing download...",
    });
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const res = await invoke<{ action: string; message: string }>("download_and_install_update", {
        downloadUrl: target.downloadUrl,
        assetName: target.assetName,
        sha256Url: target.sha256Url ?? null,
      });
      toast.success(res.message);
      if (res.action !== "restarting") {
        installingUpdateRef.current = false;
        setInstallingUpdate(false);
      }
    } catch (err) {
      reportFailure("invoke", err);
      installingUpdateRef.current = false;
      setInstallingUpdate(false);
      setUpdateProgress(null);
      setUpdateError(err instanceof Error ? err.message : String(err));
      toast.error(
        fmt(tRef.current.settings.update.installFailedToast, {
          err: err instanceof Error ? err.message : String(err),
        })
      );
    }
  }, []);

  const handleCheckUpdate = useCallback(async (silent = false) => {
    if (!isTauriEnv()) return;
    setCheckingUpdate(true);
    setUpdateError(null);
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const res = await invoke<UpdateCheckResult>("check_app_update");
      updateInfoRef.current = res;
      setUpdateInfo(res);
      if (res.hasUpdate) {
        const shouldNotify =
          !silent || notifiedUpdateVersionRef.current !== res.latestVersion;
        if (shouldNotify) {
          notifiedUpdateVersionRef.current = res.latestVersion;
          const canOneClick = Boolean(res.canInstallInApp && res.downloadUrl && res.assetName);
          toast.info(
            fmt(tRef.current.settings.update.availableToast, { version: res.latestVersion }),
            {
              duration: 12000,
              action: {
                label: canOneClick
                  ? tRef.current.settings.update.updateNowAction
                  : tRef.current.settings.update.viewUpdateAction,
                onClick: () => {
                  navigate({ tab: "settings" });
                  if (canOneClick) {
                    void handleInstallUpdate(res);
                  }
                },
              },
            }
          );
        }
      } else if (!silent) {
        toast.success(fmt(tRef.current.settings.update.upToDateToast, { version: res.currentVersion }));
      }
    } catch (err) {
      reportFailure("invoke", err);
      const message = err instanceof Error ? err.message : String(err);
      setUpdateError(message);
      if (!silent) {
        toast.error(
          fmt(tRef.current.settings.update.checkFailedToast, {
            err: message,
          })
        );
      }
    } finally {
      setCheckingUpdate(false);
    }
  }, [handleInstallUpdate, navigate]);

  const handleOpenExternalUrl = useCallback(async (url: string) => {
    if (!url) return;
    if (isTauriEnv()) {
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        await invoke("open_external_url", { url });
        return;
      } catch (err) {
        reportFailure("invoke", err);
        // fallback below
      }
    }
    window.open(url, "_blank", "noopener,noreferrer");
  }, []);

  useEffect(() => {
    if (!isTauriEnv()) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;

    void import("@tauri-apps/api/event").then(({ listen }) =>
      listen<UpdateProgressPayload>("app-update-progress", (event) => {
        if (!disposed) {
          setUpdateProgress(event.payload);
        }
      }).then((fn) => {
        if (disposed) {
          fn();
        } else {
          unlisten = fn;
        }
      })
    );

    const startupTimer = window.setTimeout(() => {
      if (!disposed) {
        void handleCheckUpdate(true);
      }
    }, 3000);

    return () => {
      disposed = true;
      window.clearTimeout(startupTimer);
      if (unlisten) unlisten();
    };
  }, [handleCheckUpdate]);

  // Run the version-specific post-update check once per backend.
  useEffect(() => {
    if (!online) return;

    if (!isTauriEnv() || postUpdateSyncTriggeredRef.current) return;
    postUpdateSyncTriggeredRef.current = true;

    let cancelled = false;
    void (async () => {
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        const res = await invoke<PostUpdateSyncResult>("run_post_update_sync");
        if (cancelled || !res?.ran) return;
        void refreshHarnesses(false);
        if (!res.applyOk) {
          toast.error(
            fmt(tRef.current.settings.update.postUpdateApplyFailedTitle, {
              version: res.currentVersion,
            }),
            {
              description: res.applyError || tRef.current.settings.update.postUpdateCheckHint,
              duration: 12000,
              action: {
                label: tRef.current.harnesses.goConfigure,
                onClick: () => navigate({ tab: "harnesses" }),
              },
            }
          );
        } else if (!res.doctorOk && res.failedChecks.length > 0) {
          const preview = res.failedChecks.slice(0, 2).join(" · ");
          toast.warning(
            fmt(tRef.current.settings.update.postUpdateDoctorWarnTitle, {
              version: res.currentVersion,
              count: String(res.failedChecks.length),
            }),
            {
              description: `${preview} — ${tRef.current.settings.update.postUpdateCheckHint}`,
              duration: 12000,
              action: {
                label: tRef.current.harnesses.goConfigure,
                onClick: () => navigate({ tab: "harnesses" }),
              },
            }
          );
        }
        if (res.irohUpdateTriggered) {
          const ver = res.irohUpdateTargetVersion?.replace(/^v/i, "");
          toast.info(
            ver
              ? fmt(tRef.current.federation.irohPostUpdateSyncToastVersion, { version: ver })
              : tRef.current.federation.irohPostUpdateSyncToast,
            { duration: 8000 }
          );
          void refreshFederation();
        }
      } catch (err) {
        reportFailure("invoke", err);
        if (!cancelled) {
          postUpdateSyncTriggeredRef.current = false;
        }
      }
    })();

    return () => {
      cancelled = true;
    };
  }, [online, refreshHarnesses, refreshFederation, navigate]);
  return {
    updateInfo, checkingUpdate, installingUpdate, updateProgress,
    updateError, handleInstallUpdate, handleCheckUpdate, handleOpenExternalUrl,
  };
}
