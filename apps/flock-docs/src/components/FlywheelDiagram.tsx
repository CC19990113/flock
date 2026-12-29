'use client';

import React, { useState } from 'react';
import Link from 'next/link';
import { HARNESSES } from '@/lib/data';

export function FlywheelDiagram({ locale }: { locale: 'zh' | 'en' }) {
  const isEn = locale === 'en';
  const base = isEn ? '/docs/en' : '/docs';
  const [idx, setIdx] = useState(0);

  const steps = [
    {
      num: '01',
      title: isEn ? 'DISCOVER' : '发现节点',
      sub: isEn ? 'Roster & Sessions' : 'Roster 与会话索引',
      desc: isEn
        ? 'Inspect online harnesses, permissions, idle/busy status, and registered workspaces before sending.'
        : '派发前读取在线 Harness、权限位、忙碌/空闲状态与已注册工作区。',
      code: 'flock_roster() -> flock_list_sessions({ peer_id: "dsh" })',
      href: `${base}/harnesses/overview/`,
    },
    {
      num: '02',
      title: isEn ? 'ROUTE' : '队列路由',
      sub: isEn ? 'Idle Debounce Queue' : 'Busy-Aware 防抖队列',
      desc: isEn
        ? 'Messages sent to busy peers queue safely and flush only when the target session settles into idle.'
        : '目标会话忙碌时安全进入防抖队列，等待空闲后再精准投递不打断思考。',
      code: 'flock_send({ targets: [{ peer_id: "dsh", session_strategy: { kind: "existing", session_id } }] })',
      href: `${base}/tools/messaging-and-rooms/`,
    },
    {
      num: '03',
      title: isEn ? 'ORCHESTRATE' : '任务编排',
      sub: isEn ? 'Goal DAG & Worktree' : 'Goal DAG 与写时复制工作区',
      desc: isEn
        ? 'Run flat DAG tasks with blocked_by, lock_key, verify_cmd, isolated CoW worktrees, and cross-machine peers.'
        : '扁平 DAG 支持依赖、互斥锁、验证命令门禁、CoW 独立工作区与跨机联邦节点。',
      code: 'flock_goal({ operation: "create", tasks: [{ key: "api", assignee_peer: "win:claude" }] })',
      href: `${base}/tools/goal-dag/`,
    },
    {
      num: '04',
      title: isEn ? 'REMEMBER' : '长期记忆',
      sub: isEn ? 'SessionGraph v7 & Vault' : 'SessionGraph v7 与 Vault',
      desc: isEn
        ? 'Progressive L1–L4 recall across 10 sources synced bidirectionally with Markdown Vault notes.'
        : '跨 10 大源执行 L1–L4 渐进披露检索，并与 Markdown Vault 双向同步。',
      code: 'flock_memory({ operation: "recall", query: "migration v7", limit: 6 })',
      href: `${base}/memory/sessiongraph-v7/`,
    },
  ];

  const cur = steps[idx];

  return (
    <div className="fb-card" style={{ padding: 'clamp(22px,3vw,32px)', borderRadius: 26 }}>
      <div style={{ display: 'flex', flexWrap: 'wrap', justifyContent: 'space-between', alignItems: 'flex-end', gap: 12, marginBottom: 20 }}>
        <div>
          <p className="fb-eyebrow">{isEn ? 'ARCHITECTURE FLYWHEEL' : '闭环协作飞轮'}</p>
          <h2 className="fb-h2">{isEn ? 'How work flows through Flock' : '任务如何在 Flock 内闭环流转'}</h2>
        </div>
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, fontSize: 12.5, color: 'var(--ink-3)' }}>
          <span className="fb-mini-avatars">
            {HARNESSES.slice(0, 4).map((h) => (
              <img key={h.id} src={h.avatar} width={20} height={20} alt="" />
            ))}
          </span>
          {isEn ? 'Click or hover any stage' : '点击或悬停节点查看'}
        </span>
      </div>
      <div className="fb-grid-4">
        {steps.map((s, i) => (
          <button
            key={s.num}
            type="button"
            onClick={() => setIdx(i)}
            onMouseEnter={() => setIdx(i)}
            className={`fb-stage-btn${i === idx ? ' is-active' : ''}`}
          >
            <span style={{ font: '700 11px/1 var(--mono)', color: 'var(--accent)' }}>{s.num}</span>
            <strong style={{ fontSize: 15 }}>{s.title}</strong>
            <small style={{ fontSize: 12.5, color: 'var(--ink-3)' }}>{s.sub}</small>
          </button>
        ))}
      </div>
      <div className="fb-grid-2" style={{ marginTop: 18, padding: 18, borderRadius: 18, background: 'var(--paper-2)', border: '1px solid var(--line)', alignItems: 'center' }}>
        <div>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 8, gap: 8 }}>
            <span className="bus-tag">{cur.num} · {cur.title}</span>
            <Link href={cur.href} style={{ fontSize: 13, fontWeight: 600, color: 'var(--accent)', textDecoration: 'none' }}>
              {isEn ? 'Read module →' : '阅读模块 →'}
            </Link>
          </div>
          <p style={{ margin: 0, fontSize: 14, color: 'var(--ink-2)', lineHeight: 1.65 }}>{cur.desc}</p>
        </div>
        <div className="fb-code-bar">
          <pre><code>{cur.code}</code></pre>
        </div>
      </div>
    </div>
  );
}
