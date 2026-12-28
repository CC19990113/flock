import { useId, useLayoutEffect, useRef, useState } from "react";
import { Archive, ArchiveRestore, Copy, Trash2 } from "lucide-react";
import { Button, ConfirmDialog, Drawer, Field, UiSwitch } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import { useDesktop } from "../../../../runtime";
import type { UpdateRoomRequest } from "../../../../types";
import { getComposerMessages } from "../../composer";
import type { RoomsPageProps, RoomWithWorkspace } from "./RoomsPage";
import { roomMessages } from "./messages";
import { copyToClipboard } from "./session";
import styles from "./Timeline.module.css";

const extraLabels = {
  en: {
    members: "Room members", add: "Add member", remove: "Remove",
    unrestricted: "No member restrictions.", empty: "No members.",
    last: "Cannot remove the last member.", workspace: "Workspace", worktree: "Worktree",
    unset: "No workspace or worktree set.",
  },
  "zh-CN": {
    members: "房间成员", add: "添加成员", remove: "移除",
    unrestricted: "未限制房间成员。", empty: "暂无成员。",
    last: "不能移除最后一名成员。", workspace: "工作区", worktree: "工作树",
    unset: "未设置工作区或工作树。",
  },
};

type UpdateRoomPatch = UpdateRoomRequest & { members?: string[] };
type Props = Pick<RoomsPageProps, "peers" | "onUpdateRoom" | "onDeleteRoom"> & {
  room: RoomWithWorkspace;
  close: () => void;
  onArchived: () => void;
};

export function RoomDetails({ room, peers, onUpdateRoom, onDeleteRoom, close, onArchived }: Props) {
  const { t, resolvedLocale } = usePreferences();
  const labels = roomMessages[resolvedLocale];
  const extra = extraLabels[resolvedLocale];
  const composer = getComposerMessages(resolvedLocale.startsWith("zh") ? "zh" : "en");
  const { online, sleeping } = useDesktop();
  const [draft, setDraft] = useState<string | null>(null);
  const [selection, setSelection] = useState("");
  const [confirm, setConfirm] = useState<"delete" | { peer: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const locked = useRef(false);
  const mounted = useRef(false);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const titleId = useId();
  const title = room.title || room.id;
  const disabled = !online || sleeping;
  const members = [...new Set(room.members?.map(id => id.trim()).filter(id => id && id.toLowerCase() !== "human"))];
  const available = peers.map(peer => ({ ...peer, id: peer.id.trim() }))
    .filter(peer => peer.id && peer.id.toLowerCase() !== "human" && !members.includes(peer.id));
  const nextPeer = available.some(p => p.id === selection) ? selection : "";
  const defaultCwd = room.default_cwd?.trim();
  const worktreeId = room.worktree_id?.trim();
  const optedIn = room.cloud_opt_in_peers ?? [];
  const cloud = new Set([
    ...peers.filter(p => p.endpoint.kind === "cloud_pull" || p.harness_kind === "cloud").map(p => p.id),
    ...optedIn,
  ]);

  async function change(patch: UpdateRoomPatch | "delete") {
    if (disabled) throw new Error(labels.offline);
    if (locked.current) return;
    locked.current = true;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      if (patch === "delete") {
        await onDeleteRoom(room.id);
        if (mounted.current) close();
      } else {
        await onUpdateRoom(room.id, patch);
        if (!mounted.current) return;
        if (patch.title) setDraft(null);
        if (patch.members) setSelection("");
        if (patch.cloud_opt_in_peers) setNotice(t.rooms.cloudOptInSavedToast);
        if (patch.archived !== undefined) {
          close();
          if (patch.archived) onArchived();
        }
      }
      setConfirm(null);
    } catch (cause) {
      if (confirm) throw cause;
      setError(cause instanceof Error && cause.message ? cause.message : labels.actionFailed);
    } finally {
      locked.current = false;
      setBusy(false);
    }
  }

  return <Drawer open title={labels.details} busy={busy} onOpenChange={open => { if (!open) close(); }}>
    <div className={styles.details}>
      <strong>{title}</strong>
      <Button variant="ghost" title={t.rooms.copyRoomIdTooltip}
        onClick={async () => setNotice(await copyToClipboard(room.id)
          ? t.rooms.copiedRoomIdToast : labels.copyFailed)}>
        <Copy size={15} aria-hidden /><code>{room.id}</code>
      </Button>
      {disabled && <div role="status">{labels.offline}</div>}
      {notice && <div role="status">{notice}</div>}
      {error && <div role="alert" className={styles.error}>{error}</div>}
      <form className={styles.details} onSubmit={event => {
        event.preventDefault();
        if (draft?.trim() && draft.trim() !== room.title && !disabled) void change({ title: draft.trim() });
      }}>
        <Field htmlFor={titleId} label={t.rooms.renameTitle}>
          <input type="text" value={draft ?? room.title} disabled={disabled || busy}
            onChange={event => setDraft(event.target.value)} />
        </Field>
        <Button type="submit" variant="primary" disabled={disabled || busy || !draft?.trim() || draft.trim() === room.title}>
          {t.rooms.renameSave}
        </Button>
      </form>
      <section className={styles.details} aria-label={extra.members}>
        <strong>{extra.members}</strong>
        {!members.length && <span className={styles.note}>
          {room.members ? extra.empty : extra.unrestricted}
        </span>}
        {members.map(peer => <div className={styles.memberRow} key={peer}>
          <span>@{peer}</span>
          <Button variant="ghost" aria-label={`${extra.remove} @${peer}`}
            disabled={disabled || busy || members.length <= 1}
            onClick={() => {
              if (members.length > 1) void change({ members: members.filter(id => id !== peer) });
            }}>{extra.remove}</Button>
        </div>)}
        {members.length === 1 && <span className={styles.note}>{extra.last}</span>}
        {available.length > 0 && <div className={styles.memberRow}>
          <select aria-label={composer.peers} disabled={disabled || busy} value={nextPeer}
            onChange={event => setSelection(event.currentTarget.value)}>
            <option value="">{composer.peers}</option>
            {available.map(peer => <option key={peer.id} value={peer.id}>@{peer.id}</option>)}
          </select>
          <Button disabled={disabled || busy || !nextPeer}
            onClick={() => { if (nextPeer) void change({ members: [...members, nextPeer] }); }}>
            {extra.add}
          </Button>
        </div>}
      </section>
      <section className={styles.details} aria-label={extra.workspace}>
        <strong>{extra.workspace}</strong>
        {defaultCwd && <div>{composer.cwd} <code>{defaultCwd}</code></div>}
        {worktreeId && <div>{extra.worktree} <code>{worktreeId}</code></div>}
        {!defaultCwd && !worktreeId && <span className={styles.note}>{extra.unset}</span>}
      </section>
      {cloud.size > 0 && <section className={styles.details}>
        <strong>{t.rooms.cloudOptInTitle}</strong>
        <span className={styles.note}>{t.rooms.cloudOptInWarning}</span>
        {[...cloud].map(peer => <div key={peer} className={styles.line}>
          <UiSwitch checked={optedIn.includes(peer)} disabled={busy || disabled}
            ariaLabel={fmt(t.rooms.cloudOptInToggleAria, { peer })}
            onCheckedChange={enabled => {
              if (enabled) setConfirm({ peer });
              else void change({ cloud_opt_in_peers: optedIn.filter(id => id !== peer) });
            }} />
          <span>@{peer}</span>
        </div>)}
      </section>}
      <div className={styles.line}>
        <Button disabled={busy || disabled} onClick={() => void change({ archived: !room.archived })}>
          {room.archived ? <ArchiveRestore size={15} aria-hidden /> : <Archive size={15} aria-hidden />}
          {room.archived ? t.rooms.unarchiveRoom : t.rooms.archiveRoom}
        </Button>
        <Button disabled={busy || disabled} variant="danger" onClick={() => setConfirm("delete")}>
          <Trash2 size={15} aria-hidden />{t.rooms.deleteRoom}
        </Button>
      </div>
    </div>
    {confirm && <ConfirmDialog open busy={busy} destructive={confirm === "delete"}
      title={confirm === "delete" ? t.rooms.deleteRoomTitle : t.rooms.cloudOptInTitle}
      description={confirm === "delete" ? fmt(t.rooms.deleteRoomConfirm, { title }) :
        fmt(labels.cloudConfirm, { peer: confirm.peer, room: title }) + " " + t.rooms.cloudOptInWarning}
      cancelLabel={t.rooms.cancel} confirmLabel={confirm === "delete" ? t.rooms.deleteRoom : labels.allow}
      onOpenChange={open => { if (!open) setConfirm(null); }}
      onConfirm={() => change(confirm === "delete" ? "delete" :
        { cloud_opt_in_peers: [...new Set([...optedIn, confirm.peer])] })} />}
  </Drawer>;
}
