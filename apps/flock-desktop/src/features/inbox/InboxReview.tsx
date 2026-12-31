import { useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import type { Decision, InboxInput, Outcome } from "./actions";
import { inboxMessages, type InboxLocale } from "./messages";

export type SubmitDecision = (decision: Decision, input: InboxInput) => Promise<Outcome>;

interface ReviewProps {
  decision: Decision;
  locale: InboxLocale;
  onSubmit: SubmitDecision;
}

export function InboxReview({ decision, locale, onSubmit }: ReviewProps) {
  const t = inboxMessages[locale];
  const [text, setText] = useState("");
  const [status, setStatus] = useState<Outcome | "pending">();
  const pending = useRef(false);
  const locked = status === "pending" || status === "submitted" || status === "changed" || status === "unconfirmed";
  const { type, detail } = decision;

  async function send(input: InboxInput) {
    if (pending.current || locked) return;
    pending.current = true;
    setStatus("pending");
    try {
      setStatus(await onSubmit(decision, input));
    } catch {
      setStatus("failed");
    } finally {
      pending.current = false;
    }
  }

  return (
    <div className="space-y-2 rounded-lg border border-border bg-muted/40 p-2">
      {detail && <p className="max-h-40 overflow-auto whitespace-pre-wrap">{detail}</p>}
      {type === "answer" && (
        <Textarea aria-label={t.draft} placeholder={t.draft} value={text} disabled={locked}
          className="max-h-32 resize-y text-xs" onChange={event => setText(event.target.value)} />
      )}
      <div className="flex flex-wrap gap-2">
        <Button type="button" size="sm" className="h-7" disabled={locked || (type === "answer" && !text.trim())}
          onClick={() => void send(type === "answer" ? { action: "answer", text }
            : { action: type === "retry" ? "retry" : "approve" })}>
          {type === "room" ? t.roomAction : t[type]}
        </Button>
        {type === "room" && (
          <Button type="button" size="sm" variant="outline" className="h-7 text-destructive" disabled={locked}
            onClick={() => void send({ action: "deny" })}>
            {t.deny}
          </Button>
        )}
      </div>
      <p role="status" className="text-muted-foreground empty:hidden">{status && t[status]}</p>
    </div>
  );
}
