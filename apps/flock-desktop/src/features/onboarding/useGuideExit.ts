import { useLayoutEffect, useRef } from "react";
import { exitGuide, type ExitReason } from "./model";

export function useGuideExit(open: boolean, step: number) {
  const exiting = useRef(false);
  useLayoutEffect(() => {
    exiting.current = !open;
    return () => { exiting.current = true; };
  }, [open]);

  function leave(reason: ExitReason) {
    if (!open || exiting.current) return null;
    exiting.current = true;
    return exitGuide(reason, step);
  }

  return { leave, exiting };
}
