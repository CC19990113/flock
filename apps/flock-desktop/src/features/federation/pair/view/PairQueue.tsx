import { useId, useState } from "react";
import { ArrowDownLeft, ArrowUpRight, ChevronsRight, Clock3 } from "lucide-react";
import { toast } from "sonner";
import { api, formatDateTime } from "../../../../api";
import { AsyncState, Badge, Button, ConfirmDialog, Field } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import type { PairQueueItem } from "../model";
import type { Controller } from "./useFederation";
import styles from "./pair.module.css";

type Decision = { row: PairQueueItem; approve: boolean };

export function PairQueue({ c }: { c: Controller }) {
  const { queue, pairs, f, m, locale } = c;
  const [decision, setDecision] = useState<Decision | null>(null);
  const ready = pairs.resource.status === "ready" && !pairs.resource.refreshing && c.online;
  const count = queue.filter(row => row.needsDecision).length;

  async function confirm() {
    if (!decision) return;
    const { row, approve } = decision;
    const current = queue.find(item => item.key === row.key);
    if (!ready || !current?.needsDecision || current.nodeId !== row.nodeId ||
        current.verificationCode !== row.verificationCode || current.expiresAt !== row.expiresAt ||
        current.expiresAt <= Date.now()) throw new Error(m.changed);
    await c.run(() => approve ? api.approvePairRequest(row.requestId) : api.rejectPairRequest(row.requestId),
      result => {
        if (result?.request_id !== row.requestId || result.status !== (approve ? "approved" : "rejected")) {
          throw new Error(m.changed);
        }
        setDecision(null);
        toast.success(approve ? fmt(f.approvedToast, { name: row.name }) : f.rejectedToast);
      }, pairs.readBack);
  }

  return (
    <section className={styles.panel} aria-label={m.queue}>
      <div className={styles.line}>
        <h2>{m.queue} · {queue.length}</h2>
        {count > 0 && <Badge tone="warning">{fmt(f.incomingPairTitle, { count })}</Badge>}
      </div>
      {c.online && <AsyncState resource={pairs.resource}>{() =>
        !queue.length && ready ? <p>{m.empty}</p> : null}
      </AsyncState>}
      {queue.length > 0 && <ul className={styles.requests} tabIndex={0} aria-label={m.queue}>
        {queue.map(row => {
          const incoming = row.direction === "incoming";
          const Icon = incoming ? ArrowDownLeft : ArrowUpRight;
          const tone = row.status === "approved" ? "success" : row.status === "rejected" ? "danger"
            : row.status === "expired" ? "neutral" : row.needsDecision ? "warning" : "info";
          return (
            <li key={row.key} data-pair-key={row.key} className={styles.row}>
              <div className={styles.flow}>
                <div className={styles.line}>
                  <span className={styles.direction}><Icon size={15} aria-hidden />{m[row.direction]}</span>
                  <strong>{row.name || row.nodeId}</strong>
                  <Badge tone={tone}>{m[row.status]}</Badge>
                  {row.status === "pending" && <span>{f.verifyCodeLabel} <code>{row.verificationCode}</code></span>}
                </div>
                <div className={styles.muted}>{[row.nodeId, row.os, row.ip, row.url].filter(Boolean).join(" · ")}</div>
                <div className={styles.time}><Clock3 size={13} aria-hidden />{m.expires} {formatDateTime(row.expiresAt, locale)}</div>
                {row.error && <div className={styles.error}>{row.error}</div>}
              </div>
              <div className={styles.line}>
                {row.hubId && <Button variant="ghost" onClick={() => c.setHubId(row.hubId)}>
                  {m.linked}<ChevronsRight size={15} aria-hidden />
                </Button>}
                {row.needsDecision && <>
                  <Button disabled={!ready || c.busy} onClick={() => setDecision({ row, approve: false })}>{f.rejectBtn}</Button>
                  <Button variant="primary" disabled={!ready || c.busy} onClick={() => setDecision({ row, approve: true })}>
                    {f.approveBtn}
                  </Button>
                </>}
              </div>
            </li>
          );
        })}
      </ul>}
      {decision && <ConfirmDialog open busy={c.busy} onOpenChange={open => { if (!open) setDecision(null); }}
        title={decision.approve ? f.approveBtn : f.rejectBtn}
        description={<div className={styles.stack}>
          <strong>{decision.row.name} · {decision.row.nodeId}</strong>
          <span>{decision.row.ip} {decision.row.url}</span>
          <span>{f.verifyCodeLabel} <code>{decision.row.verificationCode}</code></span>
          {decision.approve ? m.approval : m.rejection}
        </div>}
        destructive={!decision.approve} confirmLabel={decision.approve ? f.approveBtn : f.rejectBtn}
        cancelLabel={f.cancelBtn} onConfirm={confirm} />}
    </section>
  );
}

export function PairDiscovery({ c }: { c: Controller }) {
  const { status, m, f, pairs } = c;
  const [url, setUrl] = useState("");
  const [prefixes, setPrefixes] = useState<Record<string, string>>({});
  const id = useId();
  const blocked = c.blocked || pairs.resource.status !== "ready" || pairs.resource.refreshing;

  function send(target: string, node?: string) {
    if (blocked || !target.trim()) return;
    const prefix = node ? prefixes[node]?.trim() : undefined;
    void c.run(() => api.initiatePairing({ target_url: target.trim(), peer_prefix: prefix || undefined }), tracker => {
      if (!node) setUrl("");
      toast.success(fmt(f.pairStartedToast, { code: tracker.verification_code }));
    }, pairs.readBack);
  }

  return (
    <details className={styles.panel}>
      <summary>{m.pairing} · {status.discovered_lan_nodes.length}</summary>
      <p>{f.lanDesc}</p>
      {status.discovered_lan_nodes.length === 0 && <p>{f.lanEmpty}</p>}
      {status.discovered_lan_nodes.map((n, index) => (
        <div key={n.node_id} className={styles.row}>
          <div className={styles.flow}>
            <strong>{n.display_name} · {n.os}</strong>
            <span className={styles.muted}>{n.url} · {m.members} {n.peer_count}</span>
          </div>
          {n.already_paired || !n.allow_pairing
            ? <Badge>{n.already_paired ? f.pairedBadge : f.pairingDisabledBadge}</Badge>
            : <>
              <Field label={f.pairPromptPrefixLabel} htmlFor={id + index}>
                <input value={prefixes[n.node_id] ?? ""} disabled={c.busy}
                  onChange={e => setPrefixes({ ...prefixes, [n.node_id]: e.target.value })} />
              </Field>
              <Button disabled={blocked} onClick={() => send(n.url, n.node_id)}>{f.pairBtn}</Button>
            </>}
        </div>
      ))}
      <form className={styles.line} onSubmit={e => { e.preventDefault(); send(url); }}>
        <div className={styles.grow}>
          <Field label={m.address} htmlFor={id + "-url"}>
            <input required placeholder={f.manualPairUrlPlaceholder} value={url} disabled={c.busy}
              onChange={e => setUrl(e.target.value)} />
          </Field>
        </div>
        <Button disabled={blocked || !url.trim()} type="submit">{f.manualPairBtn}</Button>
      </form>
    </details>
  );
}
