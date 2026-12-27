import { useLayoutEffect, useRef } from "react";
import { useViewState } from "../runtime";
import { routes, type ShellProps } from "./routes";
import styles from "./shell.module.css";

export function ViewHost({ model }: ShellProps) {
  const { activeTab } = model;
  const { Page } = routes[activeTab];
  const root = useRef<HTMLElement>(null);
  const observedTop = useRef(0);
  const [top, setTop] = useViewState(activeTab, "pageScroll", 0);
  useLayoutEffect(() => {
    // Restore only page-level scrolling. Timelines own their reading anchors.
    const pane = root.current?.querySelector<HTMLElement>(".page-scroll");
    if (!pane) return;
    observedTop.current = top;
    pane.scrollTop = top;
    const remember = () => {
      observedTop.current = pane.scrollTop;
    };
    pane.addEventListener("scroll", remember, { passive: true });
    return () => {
      pane.removeEventListener("scroll", remember);
      // React may run this cleanup after the keyed child has been detached.
      // Keep the last observed value in that case instead of reading a reset
      // scrollTop from the detached pane.
      setTop(pane.isConnected ? pane.scrollTop : observedTop.current);
    };
  }, [activeTab, top, setTop]);
  return (
    <main ref={root} className={`content-body ${styles.content}`} id="desktop-content">
      <div key={activeTab} className="tab-stage">
        <Page model={model} />
      </div>
    </main>
  );
}
