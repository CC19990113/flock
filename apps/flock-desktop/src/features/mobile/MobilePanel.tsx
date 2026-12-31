import { useState, useSyncExternalStore } from "react";
import { CircleHelp, LockKeyhole, Radio, ShieldCheck } from "lucide-react";
import type { GoalStatus } from "../../types";
import { getApprovalLabels } from "../rooms/approvals/labels";
import { MAX_REPLY, type MobileControl } from "./control";
import type { MobileItem } from "./project";
import styles from "./mobile.module.css";

type Locale = "en" | "zh-CN";

const copy = {
  en: {
    expired: "Access expired", online: "Connected", offline: "Offline",
    unauthorized: "Access required", revoked: "Access revoked",
    readonly: "Read only", progress: "Progress", inbox: "To do", question: "Question",
    reply: "Your reply", send: "Send reply", review: "Review approval", confirm: "Confirm once",
    once: "Only this request will be approved. Future requests still need review.",
    sending: "Waiting for desktop…", applied: "Confirmed by desktop", denied: "Desktop denied this request",
    stale: "Request changed. Check the desktop.", unknown: "Result unknown. Check the desktop before continuing.",
    empty: "Nothing needs your attention.", noGoals: "No goals yet.",
    goals: {
      pending_approval: "Awaiting approval", active: "Active", paused: "Paused",
      needs_attention: "Needs attention", completed: "Completed", failed: "Failed", cancelled: "Cancelled",
    },
  },
  "zh-CN": {
    expired: "授权已过期", online: "已连接", offline: "已断开连接",
    unauthorized: "未授权", revoked: "授权已撤销",
    readonly: "只读", progress: "项目进度", inbox: "待办", question: "待回答",
    reply: "回复内容", send: "发送回复", review: "核对审批", confirm: "仅批准本次",
    once: "仅批准上方这一项，后续请求仍需单独确认。",
    sending: "等待桌面确认…", applied: "桌面已确认", denied: "桌面已拒绝该请求",
    stale: "请求已变更，请在桌面核对。", unknown: "结果未知，请先在桌面核对。",
    empty: "暂无待办", noGoals: "暂无目标",
    goals: {
      pending_approval: "等待批准", active: "进行中", paused: "已暂停",
      needs_attention: "需要关注", completed: "已完成", failed: "失败", cancelled: "已取消",
    },
  },
} satisfies Record<Locale, { goals: Record<GoalStatus, string> } & Record<string, unknown>>;

type PanelProps = { control: MobileControl; locale: Locale };

function Reply({ control, locale, item }: PanelProps & { item: MobileItem }) {
  const [draft, setDraft] = useState("");
  const t = copy[locale];
  return (
    <>
      <textarea
        aria-label={t.reply + " · " + item.title}
        placeholder={t.reply}
        rows={2}
        maxLength={MAX_REPLY}
        value={draft}
        onChange={event => setDraft(event.currentTarget.value)}
      />
      <div className={styles.row}>
        <small>{draft.length} / {MAX_REPLY}</small>
        <button
          type="button"
          disabled={!draft.trim() || draft.length > MAX_REPLY}
          onClick={() => void control.answer(item, draft)}
        >
          {t.send}
        </button>
      </div>
    </>
  );
}

export function MobilePanel({ control, locale }: PanelProps) {
  const { board, status, allowed, outcomes, revision, notice } = useSyncExternalStore(
    control.subscribe, control.getSnapshot, control.getSnapshot,
  );
  const t = copy[locale];
  const labels = getApprovalLabels(locale);
  const connected = status === "online" && !!allowed?.size;
  const BadgeIcon = connected ? Radio : LockKeyhole;
  if (!board) {
    return (
      <section className={styles.panel} lang={locale}>
        <div className={styles.meta} role="status"><LockKeyhole size={16} />{t[status]}</div>
      </section>
    );
  }
  return (
    <section className={styles.panel} lang={locale} aria-label={board.title}>
      <header className={styles.row}>
        <h2>{board.title}</h2>
        <span className={styles.badge} role="status">
          <BadgeIcon size={14} />{connected ? t.online : t.readonly}
        </span>
      </header>
      <h3>{t.progress}</h3>
      {!board.goals.length && <p>{t.noGoals}</p>}
      {board.goals.map(goal => (
        <article className={styles.card} key={goal.id}>
          <div className={styles.row}>
            <strong>{goal.title}</strong><span>{t.goals[goal.status]}</span>
          </div>
          <div className={styles.row}>
            <progress aria-label={goal.title} value={goal.done} max={goal.total || 1} />
            <span>{goal.done} / {goal.total}</span>
          </div>
        </article>
      ))}
      <h3>{t.inbox} <span>{board.items.length}</span></h3>
      {notice && <p role="status">{t[notice]}</p>}
      {!board.items.length && <p>{t.empty}</p>}
      {board.items.map(item => {
        const outcome = outcomes?.get(item);
        const canAct = allowed?.has(item);
        return (
          <article className={styles.card} key={JSON.stringify([revision, item.target])}>
            {"question" in item ? (
              <>
                <div className={styles.meta}><CircleHelp size={16} />{t.question} · {item.goalTitle}</div>
                <strong>{item.title}</strong>
                <p>{item.question}</p>
                {canAct && <Reply control={control} locale={locale} item={item} />}
              </>
            ) : (
              <>
                <div className={styles.meta}><ShieldCheck size={16} />{labels.kind[item.kind]} · {item.peer}</div>
                <strong>{item.title}</strong>
                <p>{item.detail}</p>
                <small>{labels.source[item.source]} · {item.target.approvalId}</small>
                {canAct && (
                  <details>
                    <summary>{t.review}</summary>
                    <p>{t.once}</p>
                    <button type="button" onClick={() => void control.approve(item)}>{t.confirm}</button>
                  </details>
                )}
              </>
            )}
            {outcome && <small role="status">{t[outcome]}</small>}
            {connected && !canAct && !outcome && <small>{t.readonly}</small>}
          </article>
        );
      })}
    </section>
  );
}
