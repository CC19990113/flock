import { useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import type { HumanMessagePreview, HumanMessageRequest, HumanReplyStrategy, Room } from "@/types";
import { defaultUploadRoomAttachment } from "./composer/v2/model";
import { getTimelineV2Labels } from "./timeline/v2/labels";
import { memberKey, type RoomInteraction } from "./timeline/v2/roomCoord";

interface Props {
  room: Room;
  interaction: RoomInteraction;
  allowed: boolean;
  locale: string;
  onPreview: (id: string, body: HumanMessageRequest, signal: AbortSignal) => Promise<HumanMessagePreview>;
  onSend: (id: string, body: HumanMessageRequest, members: string, signal: AbortSignal) => Promise<void>;
}

const button = "rounded-md border border-border px-2.5 py-1.5 hover:bg-muted disabled:opacity-50";
const row = "flex flex-wrap items-center gap-2 text-xs";

export function HumanComposer(props: Props) {
  const { interaction, allowed, locale } = props;
  const { enabled, draft } = useSyncExternalStore(interaction.subscribe, interaction.getSnapshot);
  const t = getTimelineV2Labels(locale).human;
  if (!enabled || !allowed) {
    return (
      <div className={row}>
        <span className="text-muted-foreground">{t.readOnly}</span>
        {(draft.content || !!draft.attachments?.length) && <span>{t.saved}</span>}
        {!allowed && <span>{t.admin}</span>}
        <button type="button" className={button + " ml-auto"} disabled={!allowed}
          onClick={() => interaction.enable(true)}>{t.enable}</button>
      </div>
    );
  }
  return <Editor {...props} draft={draft} />;
}

function Editor({ room, interaction, locale, onPreview, onSend, draft }: Props & { draft: HumanMessageRequest }) {
  const t = getTimelineV2Labels(locale).human;
  const members = memberKey(room);
  const pending = useRef<AbortController | null>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const [busy, setBusy] = useState(false);
  const [plan, setPlan] = useState<HumanMessagePreview>();
  const [error, setError] = useState("");
  const previousMembers = useRef(members);

  useLayoutEffect(() => {
    setPlan(undefined);
    setBusy(false);
    setError(previousMembers.current !== members ? t.changed : "");
    previousMembers.current = members;
    return () => {
      pending.current?.abort();
      pending.current = null;
    };
  }, [interaction, room.id, members, draft, t.changed]);

  async function run(task: (signal: AbortSignal) => Promise<void>) {
    if (pending.current || interaction.getSnapshot().sending || !interaction.getSnapshot().enabled) return;
    const job = new AbortController();
    pending.current = job;
    setBusy(true);
    setError("");
    try {
      await task(job.signal);
    } catch (cause) {
      if (!job.signal.aborted) {
        setPlan(undefined);
        setError(cause instanceof Error ? cause.message : t.failed);
      }
    } finally {
      if (pending.current === job) {
        pending.current = null;
        setBusy(false);
      }
    }
  }

  async function review(signal: AbortSignal) {
    const next = await onPreview(room.id, draft, signal);
    if (signal.aborted || interaction.getSnapshot().draft !== draft) return;
    if (!next.targets.length || next.room_id !== room.id || next.op_id !== draft.op_id ||
        next.reply_strategy !== draft.reply_strategy || !next.fingerprint) throw new Error(t.changed);
    if (!plan) {
      setPlan(next);
      return;
    }
    setPlan(undefined);
    const targets = plan.targets.map(route => route.peer_id);
    if (next.fingerprint !== plan.fingerprint || next.targets.length !== targets.length ||
        next.targets.some((route, i) => route.peer_id !== targets[i])) throw new Error(t.changed);
    // The Hub fingerprints resolved routes. Pin the IDs to prevent a growing broadcast.
    await interaction.send(draft, () => onSend(room.id, { ...draft, targets }, members, signal));
  }

  const attachments = draft.attachments ?? [];
  const locked = busy || interaction.getSnapshot().sending;
  return (
    <div className="space-y-2 rounded-xl border border-border bg-card p-3 text-xs" aria-busy={locked}>
      <div className={row}>
        <select aria-label={t.strategy} className={button} value={draft.reply_strategy} disabled={locked || !!plan}
          onChange={e => interaction.edit({ reply_strategy: e.currentTarget.value as HumanReplyStrategy, targets: undefined })}>
          {(["single", "all", "mention_only"] as const).map(key => <option key={key} value={key}>{t[key]}</option>)}
        </select>
        {draft.reply_strategy === "single" && (
          <select aria-label={t.recipients} className={button + " max-w-52"} value={draft.targets?.[0] ?? ""}
            disabled={locked || !!plan} onChange={e => interaction.edit({
              targets: e.currentTarget.value ? [e.currentTarget.value] : undefined,
            })}>
            <option value="">{t.automatic}</option>
            {room.members?.map(id => <option key={id} value={id}>{id}</option>)}
          </select>
        )}
        <button type="button" className={button + " ml-auto"} disabled={locked}
          onClick={() => interaction.enable(false)}>{t.readOnly}</button>
      </div>
      {draft.reply_to && <div className={row}>
        <span className="truncate">{getTimelineV2Labels(locale).reply} · {draft.reply_to}</span>
        <button type="button" disabled={locked || !!plan} onClick={() => interaction.edit({ reply_to: undefined })}>{t.remove}</button>
      </div>}
      <textarea aria-label={t.message} placeholder={t.message} value={draft.content} readOnly={locked || !!plan}
        className="block max-h-40 min-h-16 w-full resize-y rounded-md bg-background p-2 text-sm"
        onChange={event => interaction.edit({ content: event.currentTarget.value })} />
      {!!attachments.length && <div className={row + " max-h-20 overflow-auto"}>
        {attachments.map((item, index) => (
          <button key={index} type="button" className={button + " max-w-full truncate"} disabled={locked || !!plan}
            aria-label={t.remove + " " + item.name}
            onClick={() => interaction.edit({ attachments: attachments.filter((_, i) => i !== index) })}>
            {item.name} {!plan && "×"}
          </button>
        ))}
      </div>}
      {error && <p role="alert" className="break-words text-destructive">{error}</p>}
      <div className={row}>
        {!plan && <>
          <input type="file" hidden ref={fileInput} aria-label={t.attach} disabled={locked} onChange={e => {
            const file = e.currentTarget.files?.[0];
            e.currentTarget.value = "";
            if (file) void run(async signal => {
              const { name, mime_type, uri, text } = await defaultUploadRoomAttachment(room.id, file);
              if (!signal.aborted && interaction.getSnapshot().draft === draft) {
                interaction.edit({ attachments: [...attachments, { name, mime_type, uri, text }] });
              }
            });
          }} />
          <button type="button" className={button} disabled={locked}
            onClick={() => fileInput.current?.click()}>{t.attach}</button>
        </>}
        {plan && <>
          <p role="status" className="max-h-20 w-full overflow-auto break-words font-medium">
            {t.recipients} ({plan.targets.length}) · {plan.targets.map(route => route.peer_id).join(", ")}
          </p>
          <button type="button" className={button} disabled={locked} onClick={() => setPlan(undefined)}>{t.edit}</button>
        </>}
        <button type="button" className="ml-auto rounded-md bg-primary px-3 py-1.5 text-primary-foreground disabled:opacity-50"
          disabled={locked || (!draft.content.trim() && !attachments.length)} onClick={() => void run(review)}>
          {locked ? t.busy : plan ? t.confirm : t.preview}
        </button>
      </div>
    </div>
  );
}
