import { useLayoutEffect, useRef, useState } from "react";
import { ArrowLeft } from "lucide-react";
import { Button } from "./Controls";
import { Drawer } from "./Dialog";
import { useUiMessages } from "./messages";
import type { Pane, SplitPaneProps } from "./index";

export function paneColumns(width: number) {
  return width >= 1100 ? 3 : width >= 760 ? 2 : 1;
}

export function SplitPane({
  primary, secondary, detail, activePane, onPaneChange, busy, labels,
}: SplitPaneProps) {
  const t = useUiMessages();
  const container = useRef<HTMLDivElement>(null);
  const detailTrigger = useRef<HTMLButtonElement>(null);
  const navTrigger = useRef<HTMLButtonElement>(null);
  const [columns, setColumns] = useState(1);
  const [localPane, setLocalPane] = useState<Pane>("primary");
  const hasDetail = detail != null;
  const selected = activePane ?? localPane;
  const current = selected === "detail" && !hasDetail ? "secondary" : selected;
  const single = columns === 1;
  const inlineDetail = hasDetail && columns === 3;
  const detailTitle = labels?.detail ?? t.detail;
  const goTo = (pane: Pane) => {
    if (busy) return;
    setLocalPane(pane);
    onPaneChange?.(pane);
  };

  useLayoutEffect(() => {
    const element = container.current;
    if (!element) return;
    const update = (width: number) => {
      if (width > 0) setColumns(paneColumns(width));
    };
    update(element.clientWidth);
    const observer = new ResizeObserver(([entry]) => update(entry.contentRect.width));
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  return (
    <div ref={container} className="ui-split">
      {(single || (hasDetail && !inlineDetail)) && (
        <div className="ui-split-nav">
          {single && (
            <Button
              ref={navTrigger}
              disabled={busy}
              onClick={() => goTo(current === "secondary" ? "primary" : "secondary")}
            >
              {current === "primary" ? labels?.secondary ?? t.secondary :
                <><ArrowLeft size={15} aria-hidden="true" />{t.back}</>}
            </Button>
          )}
          {hasDetail && (!single || current === "secondary") && (
            <Button ref={detailTrigger} disabled={busy} onClick={() => {
              if (single) navTrigger.current?.focus();
              goTo("detail");
            }}>
              {detailTitle}
            </Button>
          )}
        </div>
      )}
      <div className="ui-panes" data-columns={single ? 1 : inlineDetail ? 3 : 2}>
        {(!single || current === "primary") && (
          <section aria-label={labels?.primary ?? t.primary}>{primary}</section>
        )}
        {(!single || current === "secondary") && (
          <section aria-label={labels?.secondary ?? t.secondary}>{secondary}</section>
        )}
        {(inlineDetail || (single && current === "detail")) && (
          <section aria-label={detailTitle}>{detail}</section>
        )}
      </div>
      {columns === 2 && hasDetail && (
        <Drawer
          open={current === "detail"}
          title={detailTitle}
          busy={busy}
          returnFocusRef={detailTrigger}
          onOpenChange={open => goTo(open ? "detail" : "secondary")}
        >
          {detail}
        </Drawer>
      )}
    </div>
  );
}
