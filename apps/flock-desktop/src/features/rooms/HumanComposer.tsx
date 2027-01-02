import { useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import type { HumanMessagePreview, HumanMessageRequest, HumanReplyStrategy, PeerModelsResponse, PeerStatusSummary, Room, SendMessageResponse, SessionRef, SessionStrategy, TargetRoute } from "@/types";
import { getChannelMessages } from "./channels";
import { defaultUploadRoomAttachment, extractClipboardFiles } from "./composer/v2/model";
import { getTimelineV2Labels } from "./timeline/v2/labels";
import { memberKey, type ChannelInteraction } from "./timeline/v2/roomCoord";
import { isConcreteSessionId } from "@/runtime/decode";

interface Props {
  room: Room;
  interaction: ChannelInteraction;
  channelMemberIds?: string[];
  sendTarget?: Pick<HumanMessageRequest, "channel_id" | "channel_peers">;
  sessions?: readonly SessionRef[];
  peers?: readonly PeerStatusSummary[];
  peerModelsById?: Readonly<Record<string, PeerModelsResponse | undefined>>;
  modelsLoading?: boolean;
  onChannelSent?: (id: string) => void;
  allowed: boolean;
  locale: string;
  onPreview: (id: string, body: HumanMessageRequest, signal: AbortSignal) => Promise<HumanMessagePreview>;
  onSend: (id: string, body: HumanMessageRequest, members: string, signal: AbortSignal) => Promise<SendMessageResponse | void>;
}

const button = "rounded-md border border-border px-2.5 py-1.5 hover:bg-muted disabled:opacity-50";
const row = "flex flex-wrap items-center gap-2 text-xs";

export function HumanComposer(props: Props) {
  const { interaction, allowed, locale } = props;
  const { enabled, draft } = useSyncExternalStore(interaction.subscribe, interaction.getSnapshot, interaction.getSnapshot);
  const t = getTimelineV2Labels(locale).human;
  if (!props.channelMemberIds?.length && props.channelMemberIds) {
    return <p role="alert" className={row}>{getChannelMessages(locale).unavailable}</p>;
  }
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

function Editor(props: Props & { draft: HumanMessageRequest }) {
  const { room, interaction, locale, onPreview, onSend, draft, channelMemberIds, sendTarget, onChannelSent } = props;
  const participants = [...new Set(channelMemberIds ?? room.members)].filter(id => id.toLowerCase() !== "human");
  const zh = locale.startsWith("zh");
  const routeKey = JSON.stringify([sendTarget, participants, participants.map(id => {
    const peer = props.peers?.find(row => row.id === id);
    return [peer?.remote_node_id, peer?.endpoint, peer?.inbound_mode];
  })]);
  const t = getTimelineV2Labels(locale).human;
  const members = memberKey(room);
  const pending = useRef<AbortController | null>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const [busy, setBusy] = useState(false);
  const [plan, setPlan] = useState<HumanMessagePreview>();
  const [error, setError] = useState("");
  const [receipt, setReceipt] = useState<{ channel: ChannelInteraction; message: string }>();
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
  }, [interaction, room.id, members, routeKey, draft, t.changed]);

  async function run(task: (signal: AbortSignal) => Promise<SendMessageResponse | void>) {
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
    const payload = { ...draft, ...sendTarget };
    if (draft.targets?.some(id => !participants.includes(id))) throw new Error(t.changed);
    const next = await onPreview(room.id, payload, signal);
    if (signal.aborted || interaction.getSnapshot().draft !== draft) return;
    if (!next.targets.length || next.room_id !== room.id || next.op_id !== draft.op_id ||
        next.reply_strategy !== draft.reply_strategy || !next.fingerprint ||
        next.targets.some(route => !participants.includes(route.peer_id)) ||
        (payload.channel_id && next.channel_id !== payload.channel_id) ||
        (payload.channel_peers && next.channel_id === "main")) throw new Error(t.changed);
    if (!plan) {
      setPlan(next);
      return;
    }
    setPlan(undefined);
    const targets = plan.targets.map(route => route.peer_id);
    if (next.fingerprint !== plan.fingerprint || next.targets.length !== targets.length ||
        next.targets.some((route, i) => route.peer_id !== targets[i])) throw new Error(t.changed);
    // The Hub fingerprints the entire input and its resolved bindings. Adding
    // explicit targets now would change an implicit mention or all-members plan.
    await interaction.send(draft, async () => {
      const result = await onSend(room.id, { ...payload, preview_fingerprint: plan.fingerprint }, members, signal);
      if (!result) return;
      const acknowledged = new Set(result.deliveries.map(row => row.target_peer));
      if (result.room_id !== room.id || !result.channel_id ||
          result.deliveries.length !== targets.length || targets.some(id => !acknowledged.has(id)) ||
          (payload.channel_peers ? result.channel_id === "main" : result.channel_id !== (payload.channel_id ?? "main"))) {
        throw new Error(t.changed);
      }
      if (payload.supplement_request_id && !signal.aborted) {
        const message = result.execution_started === true
          ? zh ? "补充已进入执行" : "Supplement execution started"
          : result.execution_started === false
            ? zh ? "补充已保存，尚未执行" : "Supplement saved, execution has not started"
            : zh ? "补充已保存，执行情况待确认" : "Supplement saved, execution unconfirmed";
        setReceipt({ channel: interaction, message });
      }
      onChannelSent?.(result.channel_id);
    });
  }

  const attachments = draft.attachments ?? [];
  const locked = busy || interaction.getSnapshot().sending;
  const immutable = locked || !!plan;
  const supplement = !!draft.supplement_request_id;
  function upload(files: File[]) {
    if (immutable || !files.length) return;
    void run(async signal => {
      const additions = await Promise.all(files.map(async file => {
        const { name, mime_type, uri, text } = await defaultUploadRoomAttachment(room.id, file);
        return { name, mime_type, uri, text };
      }));
      if (!signal.aborted && interaction.getSnapshot().draft === draft) {
        interaction.edit({ attachments: [...attachments, ...additions] });
      }
    });
  }
  return (
    <div className="max-h-[48vh] space-y-2 overflow-y-auto rounded-xl border border-border bg-card p-3 text-xs" aria-busy={locked}
      onDragOver={event => event.preventDefault()}
      onDrop={event => { event.preventDefault(); upload(Array.from(event.dataTransfer.files)); }}>
      <div className={row}>
        <select aria-label={t.strategy} className={button} value={draft.reply_strategy} disabled={immutable || supplement}
          onChange={e => interaction.edit({ reply_strategy: e.currentTarget.value as HumanReplyStrategy, targets: undefined })}>
          {(["single", "all", "mention_only"] as const).map(key => <option key={key} value={key}>{t[key]}</option>)}
        </select>
        {draft.reply_strategy === "single" && (
          <select aria-label={t.recipients} className={button + " max-w-52"} value={draft.targets?.[0] ?? ""}
            disabled={locked || !!plan} onChange={e => interaction.edit({
              targets: e.currentTarget.value ? [e.currentTarget.value] : undefined,
            })}>
            <option value="">{t.automatic}</option>
            {participants.map(id => <option key={id} value={id}>{id}</option>)}
          </select>
        )}
        <button type="button" className={button + " ml-auto"} disabled={locked}
          onClick={() => interaction.enable(false)}>{t.readOnly}</button>
      </div>
      {draft.reply_to && <div className={row}>
        <span className="truncate">{supplement ? getTimelineV2Labels(locale).supplement : zh ? "引用并发起新请求" : "Quote in new request"}
          {" · "}{draft.reply_to}{supplement && <> · {draft.supplement_request_id}</>}</span>
        <button type="button" disabled={immutable} onClick={() => interaction.edit({
          reply_to: undefined, supplement_request_id: undefined,
          ...(supplement ? { reply_strategy: "single" } : {}),
        })}>{t.remove}</button>
      </div>}
      {!supplement && !plan && (
        <RouteOptions {...props} participants={participants} disabled={locked} />
      )}
      <textarea aria-label={t.message} placeholder={t.message} value={draft.content} readOnly={locked || !!plan}
        className="block max-h-40 min-h-16 w-full resize-y rounded-md bg-background p-2 text-sm"
        onPaste={event => {
          const files = extractClipboardFiles(event.clipboardData);
          if (files.length) { event.preventDefault(); upload(files); }
        }}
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
      {receipt?.channel === interaction && !draft.op_id && <p role="status">{receipt.message}</p>}
      {error && <p role="alert" className="break-words text-destructive">{error}</p>}
      <div className={row}>
        {!plan && <>
          <input type="file" hidden multiple ref={fileInput} aria-label={t.attach} disabled={locked} onChange={e => {
            const files = Array.from(e.currentTarget.files ?? []);
            e.currentTarget.value = "";
            upload(files);
          }} />
          <button type="button" className={button} disabled={locked}
            onClick={() => fileInput.current?.click()}>{t.attach}</button>
        </>}
        {plan && <>
          <div role="status" className="max-h-40 w-full space-y-1 overflow-auto break-words rounded-md bg-muted p-2">
            <p className="font-medium">{t.recipients} ({plan.targets.length}) · {sendTarget?.channel_id ??
              sendTarget?.channel_peers?.join(" + ") ?? getChannelMessages(locale).main}</p>
            {plan.targets.map(({ peer_id: id, session_strategy: strategy, model }) => {
              const session = strategy.kind === "existing" ? strategy.session_id : undefined;
              const mode = strategy.kind === "new" ? zh ? "新会话" : "New session" : zh ? "自动" : "Auto";
              const path = plan.workspaces?.[id] ?? (strategy.kind === "new" ? strategy.cwd :
                props.sessions?.find(s => s.peer_id === id && s.session_id === session)?.workspace_path);
              return <p key={id} data-preview-target={id}>
                <strong>{id}</strong> · {session ?? mode} · {model ?? (zh ? "默认模型" : "Default model")}
                {" · "}{path || (zh ? "目录待确认" : "Workspace unconfirmed")}
              </p>;
            })}
            <p className="text-muted-foreground">{zh ? "旁听" : "Observers"} · {participants.filter(id =>
              !plan.targets.some(route => route.peer_id === id)).join(", ") || (zh ? "无" : "None")}</p>
          </div>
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

function RouteOptions({ room, draft, interaction, locale, participants, disabled,
  sessions = [], peerModelsById, modelsLoading }: Props & {
  draft: HumanMessageRequest; participants: string[]; disabled: boolean;
}) {
  const zh = locale.startsWith("zh");
  const ids = draft.targets?.length ? draft.targets : participants;
  const selected = draft.routes ?? [];
  function setRoute(id: string, patch: Partial<TargetRoute>) {
    const routes = selected.filter(route => route.peer_id !== id);
    const current = selected.find(route => route.peer_id === id);
    routes.push({ peer_id: id, session_strategy: { kind: "auto" }, ...current, ...patch });
    interaction.edit({ routes });
  }
  return (
    <details className="text-xs" data-route-options="">
      <summary className="cursor-pointer text-muted-foreground">
        {zh ? "会话与模型" : "Sessions and models"} · {ids.join(", ")}
      </summary>
      <div className="mt-1.5 space-y-2">
        {ids.map(id => {
          const profile = peerModelsById?.[id];
          const route = selected.find(item => item.peer_id === id);
          const strategy = route?.session_strategy ?? { kind: "auto" };
          const pool = new Map(sessions.filter(s => s.peer_id === id && isConcreteSessionId(s.session_id))
            .map(s => [s.session_id, s.title]));
          const remembered = room.peer_sessions?.[id];
          if (isConcreteSessionId(remembered) && !pool.has(remembered)) pool.set(remembered, undefined);
          if (strategy.kind === "existing" && isConcreteSessionId(strategy.session_id) && !pool.has(strategy.session_id)) {
            pool.set(strategy.session_id, undefined);
          }
          const model = route?.model ?? "";
          const baseModel = room.peer_models?.[id] || profile?.default_model || (zh ? "默认模型" : "Default model");
          return (
            <div key={id} className={row}>
              <span className="max-w-28 truncate font-medium" title={id}>{id}</span>
              <select aria-label={(zh ? "会话 " : "Session ") + id} disabled={disabled}
                className={button + " min-w-0 max-w-60 flex-1"}
                value={strategy.kind === "existing" ? "id:" + strategy.session_id : strategy.kind}
                onChange={event => {
                  const value = event.currentTarget.value;
                  const session_strategy: SessionStrategy = value === "auto" ? { kind: "auto" }
                    : value === "new" ? { kind: "new", cwd: room.default_cwd }
                    : { kind: "existing", session_id: value.slice(3), fallback_to_new: false };
                  setRoute(id, { session_strategy });
                }}>
                <option value="auto">{zh ? "自动" : "Auto"}{isConcreteSessionId(remembered) ? " · " + remembered : ""}</option>
                <option value="new">{zh ? "新会话" : "New session"}</option>
                {[...pool].map(([sid, title]) =>
                  <option key={sid} value={"id:" + sid}>{title ? title + " · " : ""}{sid}</option>)}
              </select>
              <select aria-label={(zh ? "模型 " : "Model ") + id}
                disabled={disabled || modelsLoading || !profile?.supports_model_override}
                value={model} className={button + " min-w-0 max-w-60 flex-1"}
                onChange={event => setRoute(id, { model: event.currentTarget.value || undefined })}>
                <option value="">{baseModel}</option>
                {model && !profile?.models.some(m => m.id === model) && <option value={model}>{model}</option>}
                {profile?.models.map(m => <option key={m.id} value={m.id}>{m.label || m.id}</option>)}
              </select>
              {strategy.kind === "new" && (
                <input aria-label={(zh ? "工作目录 " : "Workspace ") + id}
                  className={button + " min-w-32 flex-1"} disabled={disabled}
                  placeholder={room.default_cwd || (zh ? "默认工作目录" : "Default workspace")}
                  value={strategy.cwd ?? ""} onChange={event => setRoute(id, {
                    session_strategy: { ...strategy, cwd: event.currentTarget.value || undefined },
                  })} />
              )}
            </div>
          );
        })}
      </div>
    </details>
  );
}
