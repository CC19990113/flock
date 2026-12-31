import { useState } from "react";
import { ArrowUpRight, RefreshCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import type { Room } from "../../types";
import { decisionFor, type Decision, type InboxModel } from "./actions";
import { inboxMessages, type InboxLocale } from "./messages";
import { InboxReview, type SubmitDecision } from "./InboxReview";
import { explain, type PullReminder } from "../github/intake";
import type { InboxItem } from "./model";

interface PanelProps {
  pulls?: readonly PullReminder[];
  onPull?: (item: PullReminder) => void;
  model: InboxModel & { rooms: readonly Pick<Room, "id" | "title">[] };
  items: readonly InboxItem[];
  locale: InboxLocale;
  onOpen: (target: InboxItem["target"]) => void;
  onSubmit: SubmitDecision;
  onRefresh: () => void;
}

export function InboxPanel({ pulls = [], onPull, model, items, locale, onOpen, onRefresh, onSubmit }: PanelProps) {
  const t = inboxMessages[locale];
  const stale = !model.online || model.reconnecting || model.authSyncing || model.sleeping ||
    model.failedReads.some(key => ["goals", "rooms", "deliveries", "sessions"].includes(key));
  const [expanded, setExpanded] = useState<Decision>();
  return (
    <>
      <header className="flex items-center justify-between border-b border-border px-3.5 py-2 text-xs font-semibold">
        <span>{t.title} · {items.length + pulls.length}</span>
        <Button type="button" size="sm" variant="ghost" className="h-7 gap-1 px-2" onClick={onRefresh}>
          <RefreshCw aria-hidden />{t.refresh}
        </Button>
      </header>
      <div className="min-h-0 divide-y divide-border overflow-y-auto overscroll-contain">
        {stale && <p role="status" className="px-3.5 py-2 text-xs text-muted-foreground">{t.stale}</p>}
        {!stale && !items.length && !pulls.length && <p className="px-4 py-8 text-center text-xs text-muted-foreground">{t.empty}</p>}
        {pulls.map(pull => (
          <article key={JSON.stringify([pull.repo, pull.number])} className="space-y-2 px-3.5 py-3 text-xs [overflow-wrap:anywhere]">
            <Badge variant="secondary">GitHub · {t.readOnly}</Badge>
            <h3 className="font-medium">{pull.repo} #{pull.number}</h3>
            <p>{explain(pull.reason, locale)}{pull.attempts != null && " · " + pull.attempts + "/2"}</p>
            <Button type="button" size="sm" variant="ghost" className="h-7 gap-1" onClick={() => onPull?.(pull)}>
              {locale === "zh-CN" ? "打开 PR" : "Open PR"}<ArrowUpRight aria-hidden />
            </Button>
          </article>
        ))}
        {items.map(item => {
          const { target } = item;
          const dispatch = item.source === "goal" && item.dispatch;
          const label = target.tab === "goals" ? t.goal : target.messageId ? t.message : t.room;
          const context = target.tab === "goals"
            ? model.goals.find(d => d.goal.id === target.goalId)?.goal.title
            : model.rooms.find(r => r.id === target.roomId)?.title ?? target.roomId;
          const decision = decisionFor(model, item);
          const open = !!decision && expanded?.revision === decision.revision && expanded.item.key === item.key;
          return (
            <article key={item.key} className="space-y-2 px-3.5 py-3 text-xs [overflow-wrap:anywhere]">
              <div className="flex items-center gap-2">
                <Badge variant={item.kind === "failure" ? "destructive" : "secondary"}>{t[item.kind]}</Badge>
                {context !== item.title && <span className="truncate text-muted-foreground">{context}</span>}
              </div>
              <h3 className="font-medium">{item.title}</h3>
              <div className="flex flex-wrap items-center gap-1.5">
                {decision ? (
                  <Button type="button" size="sm" variant="outline" className="h-7" aria-expanded={open}
                    onClick={() => setExpanded(open ? undefined : decision)}>
                    {open ? t.close : t.details}
                  </Button>
                ) : <span className="text-muted-foreground">{t.readOnly}</span>}
                <Button type="button" size="sm" variant="ghost" className="h-7 gap-1" onClick={() => onOpen(target)}>
                  {label}<ArrowUpRight aria-hidden />
                </Button>
                {dispatch && (
                  <Button type="button" size="sm" variant="ghost" className="h-7 gap-1" onClick={() => onOpen(dispatch)}>
                    {t.message}<ArrowUpRight aria-hidden />
                  </Button>
                )}
              </div>
              {open && <InboxReview decision={decision} locale={locale} onSubmit={onSubmit} />}
            </article>
          );
        })}
      </div>
    </>
  );
}
