'use client';

import React from 'react';
import Link from 'next/link';
import { FLOCK_TAG, HARNESSES, GITHUB_URL, NPM_URL, RELEASE_URL, withBase } from '@/lib/data';

export function SiteFooter({ locale }: { locale: 'zh' | 'en' }) {
  const isEn = locale === 'en';
  const base = isEn ? '/docs/en' : '/docs';

  return (
    <footer className="fb-footer">
      <div className="fb-wrap fb-footer-grid">
        <div className="fb-footer-brand">
          <Link href={isEn ? '/en/' : '/'} className="rp-brand">
            <img src={withBase('/assets/logo.png')} width={28} height={28} alt="" className="rp-brand-logo" />
            <span className="rp-brand-name">Flock</span>
            <span className="rp-brand-tag">{FLOCK_TAG}</span>
          </Link>
          <p className="fb-footer-desc">
            {isEn
              ? `Connect ${HARNESSES.length} coding tools locally and keep your existing model settings.`
              : `在本机连接 ${HARNESSES.length} 个编码工具，保留各自的模型配置。`}
          </p>
          <div className="fb-footer-pills">
            <a href={withBase('/llms.txt')}>llms.txt</a>
            <a href={withBase('/llms-full.txt')}>llms-full.txt</a>
            <a href={RELEASE_URL} target="_blank" rel="noreferrer">{FLOCK_TAG}</a>
          </div>
        </div>

        <div className="fb-footer-col">
          <h4>{isEn ? 'Docs Modules' : '文档模块'}</h4>
          <ul>
            <li><Link href={`${base}/getting-started/quickstart/`}>{isEn ? 'Getting Started' : '快速开始'}</Link></li>
            <li><Link href={`${base}/harnesses/overview/`}>{isEn ? 'Harnesses & Models' : '客户端与模型生态'}</Link></li>
            <li><Link href={`${base}/tools/overview/`}>{isEn ? 'Built-in MCP Tools' : '内置 MCP 工具'}</Link></li>
            <li><Link href={`${base}/memory/sessiongraph-v7/`}>{isEn ? 'Memory & Retrieval' : '记忆与检索'}</Link></li>
          </ul>
        </div>

        <div className="fb-footer-col">
          <h4>{isEn ? 'Operations' : '运维与安全'}</h4>
          <ul>
            <li><Link href={`${base}/cli/overview/`}>{isEn ? 'CLI Reference' : 'CLI 命令手册'}</Link></li>
            <li><Link href={`${base}/cli/setup-and-daemon/`}>{isEn ? 'Setup & Daemon' : '初始化与守护进程'}</Link></li>
            <li><Link href={`${base}/federation/iroh-and-relay/`}>{isEn ? 'Iroh & WSS Relay' : 'Iroh 与盲中继'}</Link></li>
            <li><Link href={`${base}/federation/cloud-bridge-and-security/`}>{isEn ? 'Security & Signing' : '安全与发布签名'}</Link></li>
          </ul>
        </div>

        <div className="fb-footer-col">
          <h4>{isEn ? 'Resources' : '资源与源码'}</h4>
          <ul>
            <li><Link href={isEn ? '/en/download/' : '/download/'}>{isEn ? 'Download Clients' : '下载客户端'}</Link></li>
            <li><a href={GITHUB_URL} target="_blank" rel="noreferrer">GitHub ↗</a></li>
            <li><a href={NPM_URL} target="_blank" rel="noreferrer">npm: flock-hub ↗</a></li>
            <li><a href={`${GITHUB_URL}/releases`} target="_blank" rel="noreferrer">{isEn ? 'Releases ↗' : '版本发布 ↗'}</a></li>
          </ul>
        </div>
      </div>

      <div className="fb-wrap fb-footer-bottom">
        <span>{isEn ? 'Flock · Zero-Interference Collaboration Bus' : 'Flock · 零干扰多端 Agent 协作总线'}</span>
        <span>{isEn ? `Stable ${FLOCK_TAG}` : `稳定版 ${FLOCK_TAG}`}</span>
      </div>
    </footer>
  );
}
