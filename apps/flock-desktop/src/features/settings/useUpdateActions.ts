import { useLayoutEffect, useRef, useState } from "react";
import { errorMessage, type SettingsPageProps } from "./model";
import { createUpdateLock, installTarget, officialRelease } from "./model/update";

type Pending = "check" | "install" | "release";

export function useUpdateActions(props: SettingsPageProps, desktop: boolean) {
  const { updateInfo, checkingUpdate, installingUpdate, updateError } = props;
  const target = installTarget(updateInfo);
  const release = officialRelease(updateInfo?.releaseUrl);
  const [review, setReview] = useState<string | null>(null);
  const [pending, setPending] = useState<Pending | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const [linkError, setLinkError] = useState<string | null>(null);
  const [changed, setChanged] = useState(false);
  const [outcome, setOutcome] = useState<string | null>(null);
  const [lock] = useState(createUpdateLock);
  const [unconfirmed, setUnconfirmed] = useState(false);
  const checkStart = useRef<{ info: typeof updateInfo } | null>(null);
  const error = updateError || failure;
  const blocked = !desktop || checkingUpdate || installingUpdate || !!pending;
  const canInstall = !!target && !!props.onInstallUpdate && !blocked && !error && !unconfirmed && !outcome;
  const canCheck = !!props.onCheckUpdate && !blocked && !review;
  const reviewing = !!review && review === target && canInstall;
  const latest = useRef(props);

  useLayoutEffect(() => { latest.current = props; });
  useLayoutEffect(() => () => lock.reset(), [lock]);
  useLayoutEffect(() => {
    if (review && !reviewing) {
      setReview(null);
      setChanged(true);
    }
  }, [review, reviewing]);
  useLayoutEffect(() => {
    // The legacy host discards the promise and error. Its successful IPC check
    // always publishes a fresh object, even if the version is unchanged.
    if (checkingUpdate) {
      checkStart.current ??= { info: updateInfo };
      setFailure(null);
      setUnconfirmed(false);
    } else {
      setUnconfirmed(!!checkStart.current && checkStart.current.info === updateInfo);
      checkStart.current = null;
    }
  }, [checkingUpdate, updateInfo]);
  useLayoutEffect(() => {
    setOutcome(null);
    setLinkError(null);
    setFailure(null);
  }, [updateInfo]);

  async function run(kind: Pending) {
    if (props !== latest.current) return;
    if (kind === "check" && !canCheck) return;
    if (kind === "install" && (!reviewing || review !== installTarget(latest.current.updateInfo))) return;
    if (kind === "release" && (!release || !props.onOpenReleaseUrl || review)) return;
    const ticket = lock.acquire();
    if (!ticket) return;
    setReview(null);
    setChanged(false);
    setLinkError(null);
    setPending(kind);
    if (kind !== "release") {
      setFailure(null);
      setOutcome(null);
    }
    try {
      if (kind === "release") await props.onOpenReleaseUrl!(release!);
      else if (kind === "check") await props.onCheckUpdate!();
      else {
        const result = await props.onInstallUpdate!();
        if (result && ticket.current() && installTarget(latest.current.updateInfo) === target) {
          setOutcome(result.action);
        }
      }
    } catch (reason) {
      if (!ticket.current() || updateInfo !== latest.current.updateInfo) return;
      if (kind === "release") setLinkError(errorMessage(reason));
      else setFailure(errorMessage(reason));
    } finally {
      if (ticket.finish()) setPending(null);
    }
  }

  return {
    error, linkError, release, changed, unconfirmed, canInstall, canCheck, reviewing, pending, outcome, run,
    review: () => {
      if (canInstall && !lock.busy && props === latest.current) setReview(target);
    },
    cancel: () => setReview(null),
  };
}
