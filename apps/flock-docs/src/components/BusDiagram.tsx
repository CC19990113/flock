'use client';

import React, { useEffect, useState } from 'react';
import { HARNESSES, BUS_ROUTES, withBase } from '@/lib/data';

export function BusDiagram({ locale }: { locale: 'zh' | 'en' }) {
  const isEn = locale === 'en';
  const leftNodes = HARNESSES.filter((h) => h.side === 'left');
  const rightNodes = HARNESSES.filter((h) => h.side === 'right');
  const leftYs = [90, 210, 330, 450];
  const rightYs = [66, 168, 270, 372, 474];
  const [routeIdx, setRouteIdx] = useState(0);
  const [focusedId, setFocusedId] = useState<string | null>(null);

  useEffect(() => {
    const id = window.setInterval(() => {
      if (!focusedId) setRouteIdx((i) => (i + 1) % BUS_ROUTES.length);
    }, 3400);
    return () => window.clearInterval(id);
  }, [focusedId]);

  const activeRoute = BUS_ROUTES[routeIdx];
  const activeIds = focusedId ? [focusedId] : [activeRoute.from, activeRoute.to];
  const focusedHarness = focusedId ? HARNESSES.find((h) => h.id === focusedId) : null;
  const fromH = HARNESSES.find((h) => h.id === activeRoute.from)!;
  const toH = HARNESSES.find((h) => h.id === activeRoute.to)!;

  return (
    <div className="bus-stage" onMouseLeave={() => setFocusedId(null)}>
      <div className="bus-top">
        <span className="bus-pill"><span className="fb-live-dot" />{isEn ? 'LIVE TOPOLOGY · 10 / 10 HARNESSES CONNECTED' : '实时总线拓扑 · 10 / 10 原生端在线'}</span>
        <span style={{ fontSize: 12.5, color: 'var(--ink-3)' }}>{isEn ? 'Hover or click any avatar to inspect routing' : '悬停或点击任意头像查看路由与入站模式'}</span>
      </div>

      <div className="bus-canvas">
        <svg className="bus-svg" viewBox="0 0 1000 540" preserveAspectRatio="none" aria-hidden="true">
          {leftNodes.map((h, i) => {
            const d = `M 232 ${leftYs[i]} C 350 ${leftYs[i]}, 365 270, 444 270`;
            return (
              <g key={h.id} className={`bus-edge-group ${activeIds.includes(h.id) ? 'is-active' : ''}`}>
                <path className="bus-edge-base" d={d} />
                <path className="bus-edge-flow" d={d} />
                <circle className="bus-packet" r="4"><animateMotion dur={`${2.6 + (i % 3) * 0.45}s`} repeatCount="indefinite" path={d} begin={`${i * 0.5}s`} /></circle>
              </g>
            );
          })}
          {rightNodes.map((h, i) => {
            const d = `M 556 270 C 635 270, 650 ${rightYs[i]}, 768 ${rightYs[i]}`;
            return (
              <g key={h.id} className={`bus-edge-group ${activeIds.includes(h.id) ? 'is-active' : ''}`}>
                <path className="bus-edge-base" d={d} />
                <path className="bus-edge-flow" d={d} />
                <circle className="bus-packet" r="4"><animateMotion dur={`${2.5 + (i % 3) * 0.5}s`} repeatCount="indefinite" path={d} begin={`${0.3 + i * 0.45}s`} /></circle>
              </g>
            );
          })}
        </svg>

        <div className="bus-col">
          {leftNodes.map((h) => (
            <button key={h.id} type="button" className={`bus-node ${activeIds.includes(h.id) ? 'is-active' : ''}`} onMouseEnter={() => setFocusedId(h.id)} onFocus={() => setFocusedId(h.id)} onClick={() => setFocusedId(h.id)}>
              <span className="bus-avatar-frame"><img src={h.avatar} width={40} height={40} alt={h.name} /><span className="bus-node-dot" /></span>
              <span className="bus-node-copy"><strong>{h.name}</strong><small>{isEn ? h.enRole : h.zhRole}</small></span>
            </button>
          ))}
        </div>

        <div className="bus-hub-wrap">
          <div className="bus-hub-ring r1" />
          <div className="bus-hub-ring r2" />
          <div className="bus-hub"><img src={withBase('/assets/logo.png')} width={46} height={46} alt="Flock" /><span className="bus-hub-name">flockd</span><span className="bus-hub-sub">LOCAL BUS</span></div>
        </div>

        <div className="bus-col">
          {rightNodes.map((h) => (
            <button key={h.id} type="button" className={`bus-node ${activeIds.includes(h.id) ? 'is-active' : ''}`} onMouseEnter={() => setFocusedId(h.id)} onFocus={() => setFocusedId(h.id)} onClick={() => setFocusedId(h.id)}>
              <span className="bus-avatar-frame"><img src={h.avatar} width={40} height={40} alt={h.name} /><span className="bus-node-dot" /></span>
              <span className="bus-node-copy"><strong>{h.name}</strong><small>{isEn ? h.enRole : h.zhRole}</small></span>
            </button>
          ))}
        </div>
      </div>

      <div className="bus-telemetry">
        {focusedHarness ? (
          <>
            <span className="bus-mini-peer">
              <img src={focusedHarness.avatar} width={22} height={22} alt="" />
              <strong>{focusedHarness.name}</strong>
              <span style={{ fontFamily: 'var(--mono)', fontSize: 12, color: 'var(--ink-3)' }}>· peer: {focusedHarness.peerId}{focusedHarness.alias ? ` (${focusedHarness.alias})` : ''}</span>
            </span>
            <span style={{ fontSize: 13, color: 'var(--ink-2)', flex: '1 1 200px' }}>{isEn ? focusedHarness.enDetail : focusedHarness.zhDetail}</span>
            <span className="bus-tag">{focusedHarness.inboundMode}</span>
          </>
        ) : (
          <>
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
              <span className="bus-mini-peer"><img src={fromH.avatar} width={22} height={22} alt="" /><strong>{fromH.name}</strong></span>
              <span style={{ fontFamily: 'var(--mono)', fontSize: 11.5, color: 'var(--accent)', fontWeight: 600 }}>→ flockd →</span>
              <span className="bus-mini-peer"><img src={toH.avatar} width={22} height={22} alt="" /><strong>{toH.name}</strong></span>
            </span>
            <span style={{ fontSize: 13, color: 'var(--ink-2)', flex: '1 1 200px' }}>{isEn ? activeRoute.enLabel : activeRoute.zhLabel}</span>
            <span className="bus-tag">{activeRoute.tag}</span>
          </>
        )}
      </div>
    </div>
  );
}
