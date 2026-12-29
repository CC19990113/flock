'use client';

import React, { useState } from 'react';
import { FLOCK_TAG, FLOCK_VERSION, STABLE_TAG, STABLE_VERSION, PRE_RELEASE_URL, STABLE_RELEASE_URL, GITHUB_URL, NPM_URL } from '@/lib/data';
import { RspressHeader } from './RspressHeader';
import { SiteFooter } from './SiteFooter';

export function FlockDownload({ locale }: { locale: 'zh' | 'en' }) {
  const isEn = locale === 'en';
  const dlBase = `${GITHUB_URL}/releases/download/${FLOCK_TAG}`;
  const npmCmd = 'npm install -g flock-hub && flock doctor';
  const verifyCmd = `curl -fsSLO ${dlBase}/SHA256SUMS.txt && sha256sum -c SHA256SUMS.txt`;
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const copy = async (key: string, text: string) => {
    try { await navigator.clipboard.writeText(text); } catch {}
    setCopiedKey(key);
    window.setTimeout(() => setCopiedKey(null), 1600);
  };
  const platforms = [
    { name: isEn ? 'macOS (Apple Silicon)' : 'macOS（Apple Silicon）', meta: 'arm64 · DMG + CLI', note: isEn ? 'Ad-hoc signed, not notarized.' : 'ad-hoc 签名未公证。', l1: ['Desktop DMG', `${dlBase}/Flock_${FLOCK_VERSION}_arm64.dmg`], l2: ['CLI tar.gz', `${dlBase}/flock-${FLOCK_TAG}-aarch64-apple-darwin.tar.gz`] },
    { name: isEn ? 'macOS (Intel)' : 'macOS（Intel）', meta: 'x64 · DMG + CLI', note: isEn ? 'Ad-hoc signed, not notarized.' : 'ad-hoc 签名未公证。', l1: ['Desktop DMG', `${dlBase}/Flock_${FLOCK_VERSION}_x86_64.dmg`], l2: ['CLI tar.gz', `${dlBase}/flock-${FLOCK_TAG}-x86_64-apple-darwin.tar.gz`] },
    { name: 'Windows', meta: 'x64 · NSIS + CLI', note: isEn ? 'Unsigned binary. Stable MSI remains v0.3.6.' : '未签名；稳定版 MSI 仍为 v0.3.6。', l1: ['NSIS Setup', `${dlBase}/Flock_${FLOCK_VERSION}_x64-setup.exe`], l2: ['CLI zip', `${dlBase}/flock-${FLOCK_TAG}-x86_64-pc-windows-msvc.zip`] },
    { name: 'Linux', meta: 'x64 / arm64 · CLI', note: isEn ? 'Headless daemon & CLI for servers/WSL.' : '无头服务器 / WSL / CI 节点适用。', l1: ['CLI x64', `${dlBase}/flock-${FLOCK_TAG}-x86_64-unknown-linux-gnu.tar.gz`], l2: ['CLI arm64', `${dlBase}/flock-${FLOCK_TAG}-aarch64-unknown-linux-gnu.tar.gz`] },
  ];
  return (
    <div className="fb-page">
      <RspressHeader locale={locale} />
      <section className="fb-wrap fb-hero" style={{ paddingBottom: 24 }}>
        <div className="fb-badges"><span className="fb-status-pill"><span className="fb-live-dot" />{isEn ? `Pre-release ${FLOCK_TAG} · Stable ${STABLE_TAG}` : `预发布 ${FLOCK_TAG} · 稳定版 ${STABLE_TAG}`}</span></div>
        <h1 className="fb-h1">{isEn ? 'Download Flock' : '下载 Flock'}</h1>
        <p className="fb-sub">{isEn ? 'Pre-release binaries include v7 Memory & MCP gates. npm latest tracks stable v0.3.6.' : '预发布包含最新 v7 记忆系统与权限门禁；npm latest 指向稳定版 v0.3.6。'}</p>
        <div className="fb-cta-row">
          <a className="fb-btn fb-btn-primary" href={PRE_RELEASE_URL} target="_blank" rel="noreferrer">{isEn ? `All ${FLOCK_TAG} assets (16) ↗` : `全部 ${FLOCK_TAG} 资产 (16) ↗`}</a>
          <a className="fb-btn" href={STABLE_RELEASE_URL} target="_blank" rel="noreferrer">{isEn ? `Stable ${STABLE_TAG} ↗` : `稳定版 ${STABLE_TAG} ↗`}</a>
        </div>
      </section>
      <section className="fb-wrap fb-section">
        <div className="fb-grid-2">
          {platforms.map((p) => (
            <div key={p.name} className="fb-card" style={{ padding: 24, display: 'flex', flexDirection: 'column', gap: 12 }}>
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}><strong style={{ fontSize: 19 }}>{p.name}</strong><span className="bus-tag">{p.meta}</span></div>
              <p style={{ margin: 0, fontSize: 13.5, color: 'var(--ink-3)', flex: 1 }}>{p.note}</p>
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 10 }}>
                <a className="fb-btn fb-btn-primary" href={p.l1[1]} target="_blank" rel="noreferrer">{p.l1[0]} ↓</a>
                <a className="fb-btn" href={p.l2[1]} target="_blank" rel="noreferrer">{p.l2[0]} ↓</a>
              </div>
            </div>
          ))}
        </div>
      </section>
      <section className="fb-wrap fb-section" style={{ display: 'grid', gap: 18 }}>
        <div className="fb-card" style={{ padding: 26 }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', flexWrap: 'wrap', gap: 10, marginBottom: 12 }}>
            <div><p className="fb-eyebrow">NPM WRAPPER</p><h2 className="fb-h2">{`npm (latest = ${STABLE_VERSION})`}</h2></div>
            <a className="fb-btn" href={NPM_URL} target="_blank" rel="noreferrer">npmjs.com ↗</a>
          </div>
          <div className="fb-code-bar"><pre><code>{npmCmd}</code></pre><button type="button" className="fb-copy-btn" onClick={() => copy('npm', npmCmd)}>{copiedKey === 'npm' ? (isEn ? 'Copied!' : '已复制') : (isEn ? 'Copy' : '复制')}</button></div>
        </div>
        <div className="fb-card" style={{ padding: 26 }}>
          <p className="fb-eyebrow">INTEGRITY</p><h2 className="fb-h2" style={{ marginBottom: 12 }}>{isEn ? 'Verify SHA-256 Checksums' : 'SHA-256 完整性校验'}</h2>
          <div className="fb-code-bar"><pre><code>{verifyCmd}</code></pre><button type="button" className="fb-copy-btn" onClick={() => copy('sha', verifyCmd)}>{copiedKey === 'sha' ? (isEn ? 'Copied!' : '已复制') : (isEn ? 'Copy' : '复制')}</button></div>
        </div>
      </section>
      <SiteFooter locale={locale} />
    </div>
  );
}
