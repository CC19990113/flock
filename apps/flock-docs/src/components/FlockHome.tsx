'use client';

import React, { useState } from 'react';
import Link from 'next/link';
import {
  ArrowRight,
  Blocks,
  Brain,
  Cpu,
  GitBranch,
  Rocket,
  ShieldCheck,
  Terminal,
  Wrench,
} from 'lucide-react';
import { FLOCK_TAG, STABLE_VERSION, PRE_RELEASE_URL, GITHUB_URL, HARNESSES, withBase } from '@/lib/data';
import { LiquidSlider } from './LiquidSlider';
import { BusDiagram } from './BusDiagram';
import { FlywheelDiagram } from './FlywheelDiagram';
import { RspressHeader } from './RspressHeader';
import { SiteFooter } from './SiteFooter';

export function FlockHome({ locale }: { locale: 'zh' | 'en' }) {
  const isEn = locale === 'en';
  const base = isEn ? '/docs/en' : '/docs';
  const docsHref = `${base}/`;
  const dlHref = isEn ? '/en/download/' : '/download/';

  const quickTabs = isEn
    ? [
        {
          id: 'cli',
          label: 'One-Command Setup',
          cmd: 'npm install -g flock-hub && flock init --dry-run && flock doctor',
          note: `npm latest tracks stable v${STABLE_VERSION}. For ${FLOCK_TAG} desktop clients & CLI tarballs, visit Download.`,
        },
        {
          id: 'mcp',
          label: 'MCP Dispatch',
          cmd: 'flock_send({ from_peer: "antigravity", targets: [{ peer_id: "dsh", session_strategy: { kind: "existing", session_id: "<id>" } }], content: "Run cargo test and report root cause" })',
          note: 'Always pass an existing session_id or kind: "new" + cwd for repository tasks.',
        },
        {
          id: 'goal',
          label: 'Goal DAG',
          cmd: 'flock_goal({ operation: "create", title: "Release audit", workspace_path: "/repo", tasks: [{ key: "tests", assignee_peer: "dsh" }, { key: "review", assignee_peer: "claude", blocked_by: ["tests"] }] })',
          note: 'Flat DAG with blocked_by dependencies, lock_key mutexes, verify_cmd gates, and async wakeup.',
        },
        {
          id: 'worktree',
          label: 'CoW Worktree',
          cmd: 'flock worktree create --repo-root /projects/app --name fix-api --artifact-mode cow',
          note: 'Instant copy-on-write cloning via APFS clonefile / Linux FICLONE so parallel agents never contend on Cargo locks.',
        },
      ]
    : [
        {
          id: 'cli',
          label: 'CLI 一键接入',
          cmd: 'npm install -g flock-hub && flock init --dry-run && flock doctor',
          note: `npm latest 指向稳定版 v${STABLE_VERSION}；${FLOCK_TAG} 预发布桌面端与 CLI 请前往下载页。`,
        },
        {
          id: 'mcp',
          label: 'MCP 跨端派发',
          cmd: 'flock_send({ from_peer: "antigravity", targets: [{ peer_id: "dsh", session_strategy: { kind: "existing", session_id: "<id>" } }], content: "跑一遍测试并汇报根因" })',
          note: '仓库任务请显式传 session_id 或 kind: "new" + cwd，避免落到临时目录。',
        },
        {
          id: 'goal',
          label: 'Goal DAG 编排',
          cmd: 'flock_goal({ operation: "create", title: "发版审计", workspace_path: "/repo", tasks: [{ key: "tests", assignee_peer: "dsh" }, { key: "review", assignee_peer: "claude", blocked_by: ["tests"] }] })',
          note: '扁平 DAG 编排支持依赖 blocked_by、互斥锁 lock_key、验证命令与审批门禁。',
        },
        {
          id: 'worktree',
          label: 'CoW Worktree',
          cmd: 'flock worktree create --repo-root /projects/app --name fix-api --artifact-mode cow',
          note: '基于 APFS clonefile / Linux FICLONE 写时复制克隆构建产物，多 Agent 并行构建不抢锁。',
        },
      ];

  const docModules = isEn
    ? [
        { icon: Rocket, tag: '01 · 4 pages', title: 'Getting Started', desc: 'Install via Desktop DMG / npm, 5-minute plain-English handoff, architecture, and beginner FAQ.', href: `${base}/getting-started/quickstart/` },
        { icon: Cpu, tag: '02 · 4 pages', title: 'Harnesses & Models', desc: 'All 10 native harnesses, zero-interference model policy, desktop vs CLI adapters, and session etiquette.', href: `${base}/harnesses/overview/` },
        { icon: Wrench, tag: '03 · 5 pages', title: 'Built-in MCP Tools', desc: 'Reference for all 14 MCP tools: rooms, messaging, Goal DAG, MCP gateway, worktrees, and projections.', href: `${base}/tools/overview/` },
        { icon: Brain, tag: '04 · 2 pages', title: 'Memory & Retrieval', desc: 'SessionGraph v7 across 11 sources, L1–L4 progressive disclosure, and bidirectional Markdown Vault sync.', href: `${base}/memory/sessiongraph-v7/` },
        { icon: Terminal, tag: '05 · 3 pages', title: 'CLI Reference', desc: 'Global flags, flock init/daemon/service/web/doctor, goal, mcp, skill, worktree, and workspace commands.', href: `${base}/cli/overview/` },
        { icon: ShieldCheck, tag: '06 · 2 pages', title: 'Federation & Security', desc: 'Iroh P2P NAT traversal, standalone blind WSS relay, CloudPull bridge, and release-signing trust boundaries.', href: `${base}/federation/iroh-and-relay/` },
      ]
    : [
        { icon: Rocket, tag: '01 · 4 篇', title: '快速开始（含小白 FAQ）', desc: '桌面端 / npm 安装、大白话 5 分钟首次接力、架构总览、名词速懂与高频排障。', href: `${base}/getting-started/quickstart/` },
        { icon: Cpu, tag: '02 · 4 篇', title: '客户端与模型生态', desc: '10 大原生 Harness 接入矩阵、零干扰模型原则、桌面/CLI 适配与会话礼仪规范。', href: `${base}/harnesses/overview/` },
        { icon: Wrench, tag: '03 · 5 篇', title: '内置 MCP 工具', desc: '完整覆盖 14 个内置工具：消息与房间、Goal DAG 编排、MCP 网关、CoW Worktree 与跨机投影。', href: `${base}/tools/overview/` },
        { icon: Brain, tag: '04 · 2 篇', title: '记忆与跨端检索', desc: 'SessionGraph v7 十一大源联合索引、L1–L4 渐进披露与 Markdown Vault 双向同步。', href: `${base}/memory/sessiongraph-v7/` },
        { icon: Terminal, tag: '05 · 3 篇', title: 'CLI 命令手册', desc: '全局参数、init/daemon/service/web/doctor 初始化与 goal、worktree、mcp、skill 运维命令。', href: `${base}/cli/overview/` },
        { icon: ShieldCheck, tag: '06 · 2 篇', title: '跨机联邦与安全', desc: 'Iroh P2P 打洞、独立盲 WSS 中继、CloudPull 云桥接以及发布签名信任边界。', href: `${base}/federation/iroh-and-relay/` },
      ];

  const [tabId, setTabId] = useState('cli');
  const [copied, setCopied] = useState(false);
  const currentTab = quickTabs.find((t) => t.id === tabId) || quickTabs[0];

  const copy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
    } catch {}
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1600);
  };

  return (
    <div className="fb-page">
      <RspressHeader locale={locale} />

      <section className="fb-wrap fb-hero">
        <div className="fb-hero-react" data-hero-react>
          <div className="fb-badges">
            <span className="fb-status-pill">
              <span className="fb-live-dot" />
              {isEn ? `Local-First Bus · ${FLOCK_TAG}` : `本地优先协作总线 · ${FLOCK_TAG}`}
            </span>
            <a className="fb-season-pill" href={PRE_RELEASE_URL} target="_blank" rel="noreferrer">
              {isEn ? 'GitHub Pre-Release →' : '查看预发布 →'}
            </a>
          </div>
          <h1 className="fb-h1">
            {isEn ? (
              <>Ten coding agents.<br /><span className="fb-h1-accent">One local-first bus.</span></>
            ) : (
              <>让 10 个编码 Agent，<br /><span className="fb-h1-accent">在原生工具里协同。</span></>
            )}
          </h1>
          <p className="fb-sub">
            {isEn
              ? 'Zero-interference routing, 14 built-in MCP tools, SessionGraph v7 memory, and CoW worktrees — keeping every model, provider, and API key completely untouched.'
              : '零干扰消息路由、14 个内置 MCP 工具、SessionGraph v7 长期记忆与 CoW 独立工作区——绝不改动任何客户端的模型、Provider 与 API Key。'}
          </p>
        </div>

        <LiquidSlider
          href={docsHref}
          label={isEn ? 'Slide to enter Docs' : '滑动进入文档中心'}
          doneLabel={isEn ? 'Opening Docs…' : '正在进入文档…'}
        />

        <div className="fb-cta-row">
          <Link className="fb-btn fb-btn-primary" href={dlHref}>{isEn ? 'Download Flock' : '下载客户端'}</Link>
          <Link className="fb-btn" href={docsHref}>{isEn ? 'Explore Docs' : '阅读文档'}</Link>
          <a className="fb-btn" href={withBase('/llms.txt')} style={{ fontFamily: 'var(--mono)', fontSize: 12.5 }}>llms.txt ↗</a>
          <a className="fb-btn" href={GITHUB_URL} target="_blank" rel="noreferrer">GitHub ↗</a>
        </div>
      </section>

      <section className="fb-wrap" style={{ paddingBottom: 24 }}>
        <BusDiagram locale={locale} />
      </section>

      {/* 4-Card Bento Capabilities Showcase */}
      <section className="fb-wrap fb-section">
        <div className="fb-bento-2">
          <Link className="fb-card fb-bento-card" href={`${base}/harnesses/overview/`}>
            <div className="fb-bento-head">
              <span className="fb-eyebrow">FIG 0.1 · ZERO-INTERFERENCE</span>
              <ArrowRight className="size-4 fb-bento-arrow" />
            </div>
            <h3 className="fb-bento-title">{isEn ? 'Keep every model & API key native' : '零干扰：保留每个端的原生模型与密钥'}</h3>
            <p className="fb-bento-desc">
              {isEn
                ? 'Flock manages communication only. Configure Claude, GPT, Gemini, DeepSeek, Kimi, or GLM directly inside each tool.'
                : 'Flock 只管通信总线，不代理、不覆盖任何端的模型、预设、代理或 API Key。'}
            </p>
            <div className="fb-avatar-strip">
              {HARNESSES.map((h) => (
                <img key={h.id} src={h.avatar} width={34} height={34} alt={h.name} title={h.name} />
              ))}
            </div>
          </Link>

          <Link className="fb-card fb-bento-card" href={`${base}/tools/goal-dag/`}>
            <div className="fb-bento-head">
              <span className="fb-eyebrow">FIG 0.2 · 14 MCP TOOLS & GOAL DAG</span>
              <ArrowRight className="size-4 fb-bento-arrow" />
            </div>
            <h3 className="fb-bento-title">{isEn ? 'Structured orchestration with gates' : '可依赖、可互斥、可审批的任务 DAG'}</h3>
            <p className="fb-bento-desc">
              {isEn
                ? 'Coordinate multi-peer builds using blocked_by, lock_key, verify_cmd, and non-blocking flock_wait_inbox wakeups.'
                : '用 blocked_by、lock_key、verify_cmd 与异步唤醒串联多端任务，人工把关关键审批。'}
            </p>
            <div className="fb-dag-preview">
              <span className="fb-dag-node is-done"><Blocks className="size-3.5" />tests</span>
              <span className="fb-dag-arrow">→</span>
              <span className="fb-dag-node is-active">review</span>
              <span className="fb-dag-arrow">→</span>
              <span className="fb-dag-node">approve</span>
            </div>
          </Link>

          <Link className="fb-card fb-bento-card" href={`${base}/memory/sessiongraph-v7/`}>
            <div className="fb-bento-head">
              <span className="fb-eyebrow">FIG 0.3 · SESSIONGRAPH V7 & VAULT</span>
              <ArrowRight className="size-4 fb-bento-arrow" />
            </div>
            <h3 className="fb-bento-title">{isEn ? 'L1–L4 progressive disclosure recall' : '跨 11 大源的 L1–L4 渐进记忆检索'}</h3>
            <p className="fb-bento-desc">
              {isEn
                ? 'Load compact context cards within ~1,000 tokens and drill down to exact evidence, synced with Markdown Vault.'
                : '千 token 内加载历史上下文卡片，按需下钻到原文证据，并与 Markdown Vault 双向同步。'}
            </p>
            <div className="fb-ladder">
              <span className="fb-ladder-step l1">L1 Cards</span>
              <span className="fb-ladder-step l2">L2 Timeline</span>
              <span className="fb-ladder-step l3">L3 Folded</span>
              <span className="fb-ladder-step l4">L4 Evidence</span>
            </div>
          </Link>

          <Link className="fb-card fb-bento-card" href={`${base}/tools/worktree-and-workspace/`}>
            <div className="fb-bento-head">
              <span className="fb-eyebrow">FIG 0.4 · FEDERATION & COW WORKTREE</span>
              <ArrowRight className="size-4 fb-bento-arrow" />
            </div>
            <h3 className="fb-bento-title">{isEn ? 'Parallel sandboxes across Mac & Win' : '跨机联邦与写时复制独立工作区'}</h3>
            <p className="fb-bento-desc">
              {isEn
                ? 'Clone build artifacts via APFS clonefile / Linux FICLONE and pair Mac ↔ Windows over encrypted Iroh P2P or WSS relay.'
                : 'APFS / Linux 写时复制秒级克隆产物避免锁冲突；Iroh P2P 与盲中继安全连接多台主机。'}
            </p>
            <div className="fb-dag-preview">
              <span className="fb-dag-node is-active"><GitBranch className="size-3.5" />cow worktree</span>
              <span className="fb-dag-arrow">⇄</span>
              <span className="fb-dag-node">iroh:// P2P</span>
            </div>
          </Link>
        </div>
      </section>

      {/* Quickstart Playground */}
      <section className="fb-wrap fb-section">
        <div className="fb-card" style={{ padding: 'clamp(22px,3vw,30px)', borderRadius: 26 }}>
          <div style={{ display: 'flex', flexWrap: 'wrap', justifyContent: 'space-between', alignItems: 'flex-end', gap: 14, marginBottom: 16 }}>
            <div>
              <p className="fb-eyebrow">{isEn ? 'QUICKSTART PLAYGROUND' : '快速开始实验室'}</p>
              <h2 className="fb-h2">{isEn ? 'One install, four native workflows' : '一行命令，四种原生协作流'}</h2>
            </div>
            <div className="fb-tabs">
              {quickTabs.map((t) => (
                <button key={t.id} type="button" className={`fb-tab ${t.id === tabId ? 'is-active' : ''}`} onClick={() => setTabId(t.id)}>
                  {t.label}
                </button>
              ))}
            </div>
          </div>
          <div className="fb-code-bar">
            <pre><code>{currentTab.cmd}</code></pre>
            <button type="button" className="fb-copy-btn" onClick={() => copy(currentTab.cmd)}>
              {copied ? (isEn ? 'Copied!' : '已复制') : (isEn ? 'Copy' : '复制')}
            </button>
          </div>
          <p style={{ margin: '10px 2px 0', fontSize: 13, color: 'var(--ink-3)' }}>{currentTab.note}</p>
          <div style={{ marginTop: 14, paddingTop: 12, borderTop: '1px solid var(--line)', display: 'flex', flexWrap: 'wrap', alignItems: 'center', justifyContent: 'space-between', gap: 10, fontSize: 13, color: 'var(--ink-2)' }}>
            <span>
              {isEn
                ? <>Safe for first-time users: <code>--dry-run</code> changes nothing, <code>flock rollback all</code> undoes every edit, and you can talk in plain English without writing JSON.</>
                : <>小白定心丸：<code>--dry-run</code> 零修改，随时可 <code>flock rollback all</code> 一键还原；连 JSON 都不用写，直接用大白话吩咐 AI 就行。</>}
            </span>
            <Link href={`${base}/getting-started/faq/`} style={{ fontWeight: 600, color: 'var(--accent)', textDecoration: 'none', whiteSpace: 'nowrap' }}>
              {isEn ? 'FAQ & Glossary →' : '小白词典与 FAQ →'}
            </Link>
          </div>
        </div>
      </section>

      <section className="fb-wrap fb-section">
        <FlywheelDiagram locale={locale} />
      </section>

      {/* 6-Module Docs Directory */}
      <section className="fb-wrap fb-section">
        <div style={{ display: 'flex', flexWrap: 'wrap', justifyContent: 'space-between', alignItems: 'flex-end', gap: 12, marginBottom: 20 }}>
          <div>
            <p className="fb-eyebrow">{isEn ? 'MODULAR DOCUMENTATION · 21 PAGES × 2 LOCALES' : '模块化文档中心 · 6 大模块 42 页'}</p>
            <h2 className="fb-h2">{isEn ? 'Jump straight to the module you need' : '按模块查阅，每一页都对准源码'}</h2>
          </div>
          <Link className="fb-btn" href={docsHref}>{isEn ? 'Open Docs Portal →' : '进入文档总览 →'}</Link>
        </div>
        <div className="fb-grid-3">
          {docModules.map((mod) => {
            const Icon = mod.icon;
            return (
              <Link key={mod.href} href={mod.href} className="fb-card fb-mod-card">
                <div className="fb-mod-top">
                  <span className="fb-mod-icon"><Icon className="size-4" /></span>
                  <span className="fb-mod-tag">{mod.tag}</span>
                </div>
                <strong className="fb-mod-title">{mod.title}</strong>
                <p className="fb-mod-desc">{mod.desc}</p>
                <span className="fb-mod-link">{isEn ? 'Read module →' : '浏览模块 →'}</span>
              </Link>
            );
          })}
        </div>
      </section>

      {/* 10 Harnesses Grid */}
      <section className="fb-wrap fb-section" style={{ paddingBottom: 72 }}>
        <div style={{ display: 'flex', flexWrap: 'wrap', justifyContent: 'space-between', alignItems: 'flex-end', gap: 12, marginBottom: 20 }}>
          <div>
            <p className="fb-eyebrow">NATIVE HARNESSES · 10 / 10</p>
            <h2 className="fb-h2">{isEn ? 'Every tool you already love' : '你常用的工具，全都在里面'}</h2>
          </div>
          <Link className="fb-btn" href={`${base}/harnesses/overview/`}>{isEn ? 'Full matrix & config paths →' : '完整接入矩阵与配置路径 →'}</Link>
        </div>
        <div className="fb-grid-3">
          {HARNESSES.map((h) => (
            <div key={h.id} className="fb-card" style={{ padding: 20 }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginBottom: 10 }}>
                <img src={h.avatar} width={42} height={42} alt={h.name} style={{ borderRadius: 11, boxShadow: '0 6px 16px rgba(0,0,0,0.14)' }} />
                <div>
                  <div style={{ fontWeight: 700, fontSize: 15 }}>{h.name}</div>
                  <div style={{ font: '500 11.5px/1.3 var(--mono)', color: 'var(--ink-3)' }}>
                    {h.peerId}{h.alias ? ` · ${h.alias}` : ''}
                  </div>
                </div>
              </div>
              <p style={{ margin: '0 0 12px', fontSize: 13.5, color: 'var(--ink-3)', lineHeight: 1.55 }}>
                {isEn ? h.enDetail : h.zhDetail}
              </p>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
                <span className="bus-tag">{h.inboundMode}</span>
                <span style={{ font: '500 11px/1 var(--mono)', color: 'var(--ink-3)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  {h.configPath}
                </span>
              </div>
            </div>
          ))}
        </div>
      </section>

      <SiteFooter locale={locale} />
    </div>
  );
}
