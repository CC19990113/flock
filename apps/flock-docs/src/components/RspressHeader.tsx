'use client';

import React, { useEffect, useState, type ComponentProps, type MouseEvent, type ReactNode } from 'react';
import Link from 'next/link';
import { usePathname } from 'next/navigation';
import { Languages, Moon, PanelLeft, Search, Sun } from 'lucide-react';
import { useSearchContext } from 'fumadocs-ui/contexts/search';
import { useTheme } from 'fumadocs-ui/provider/base';
import { useNotebookLayout } from 'fumadocs-ui/layouts/notebook';
import { FLOCK_TAG, GITHUB_URL, withBase } from '@/lib/data';

function normalizePath(p: string) {
  if (!p) return '/';
  const cleaned = p.split('?')[0].split('#')[0];
  if (cleaned === '/') return '/';
  return cleaned.endsWith('/') ? cleaned : `${cleaned}/`;
}

function getToggleLocaleHref(pathname: string, isEn: boolean): string {
  const norm = normalizePath(pathname);
  if (isEn) {
    if (norm === '/en/') return '/';
    if (norm === '/en/download/') return '/download/';
    if (norm === '/docs/en/') return '/docs/';
    if (norm.startsWith('/docs/en/')) return `/docs/${norm.slice('/docs/en/'.length)}`;
    return '/';
  }
  if (norm === '/') return '/en/';
  if (norm === '/download/') return '/en/download/';
  if (norm === '/docs/') return '/docs/en/';
  if (norm.startsWith('/docs/')) return `/docs/en/${norm.slice('/docs/'.length)}`;
  return '/en/';
}

function isLinkActive(href: string, pathname: string): boolean {
  const norm = normalizePath(pathname);
  const target = normalizePath(href);
  if (target === '/' || target === '/en/') return norm === target;
  if (target === '/docs/') return norm.startsWith('/docs/') && !norm.startsWith('/docs/en/');
  if (target === '/docs/en/') return norm.startsWith('/docs/en/');
  return norm === target || norm.startsWith(target);
}

function GitHubIcon() {
  return (
    <svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true">
      <path d="M12 2C6.477 2 2 6.484 2 12.017c0 4.425 2.865 8.18 6.839 9.504.5.092.682-.217.682-.483 0-.237-.008-.868-.013-1.703-2.782.605-3.369-1.343-3.369-1.343-.454-1.158-1.11-1.466-1.11-1.466-.908-.62.069-.608.069-.608 1.003.07 1.53 1.032 1.53 1.032.892 1.53 2.341 1.088 2.91.832.092-.647.35-1.088.636-1.338-2.22-.253-4.555-1.113-4.555-4.951 0-1.093.39-1.988 1.029-2.688-.103-.253-.446-1.272.098-2.65 0 0 .84-.27 2.75 1.026A9.564 9.564 0 0 1 12 6.844a9.59 9.59 0 0 1 2.504.337c1.909-1.296 2.747-1.027 2.747-1.027.546 1.379.202 2.398.1 2.651.64.7 1.028 1.595 1.028 2.688 0 3.848-2.339 4.695-4.566 4.943.359.309.678.92.678 1.855 0 1.338-.012 2.419-.012 2.747 0 .268.18.58.688.482A10.019 10.019 0 0 0 22 12.017C22 6.484 17.522 2 12 2z" />
    </svg>
  );
}

interface RspressHeaderProps {
  locale?: 'zh' | 'en';
  docsControls?: ReactNode;
  isDocs?: boolean;
}

type ViewTransitionDoc = Document & {
  startViewTransition?: (cb: () => void) => { ready: Promise<void> };
};

function HeaderInner({ locale, docsControls, isDocs }: RspressHeaderProps) {
  const pathname = usePathname() || '/';
  const { setOpenSearch } = useSearchContext();
  const { resolvedTheme, setTheme } = useTheme();
  const [mounted, setMounted] = useState(false);

  useEffect(() => {
    setMounted(true);
  }, []);

  const isEn =
    locale !== undefined
      ? locale === 'en'
      : pathname.startsWith('/en') || pathname.startsWith('/docs/en');

  const homeHref = isEn ? '/en/' : '/';
  const docsHref = isEn ? '/docs/en/' : '/docs/';
  const dlHref = isEn ? '/en/download/' : '/download/';
  const langHref = getToggleLocaleHref(pathname, isEn);

  const navLinks = isEn
    ? [
        { label: 'Overview', href: '/en/' },
        { label: 'Docs', href: '/docs/en/' },
        { label: 'Download', href: '/en/download/' },
      ]
    : [
        { label: '首页', href: '/' },
        { label: '文档', href: '/docs/' },
        { label: '下载', href: '/download/' },
      ];

  const isDark = mounted && resolvedTheme === 'dark';

  const handleToggleTheme = (e: MouseEvent<HTMLButtonElement>) => {
    const nextTheme = isDark ? 'light' : 'dark';
    const doc = document as ViewTransitionDoc;
    const reduceMotion = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;

    if (!doc.startViewTransition || reduceMotion) {
      document.documentElement.classList.toggle('dark', nextTheme === 'dark');
      document.documentElement.style.colorScheme = nextTheme;
      setTheme(nextTheme);
      return;
    }

    const rect = e.currentTarget.getBoundingClientRect();
    const x = e.clientX || rect.left + rect.width / 2;
    const y = e.clientY || rect.top + rect.height / 2;
    const endRadius = Math.hypot(
      Math.max(x, window.innerWidth - x),
      Math.max(y, window.innerHeight - y),
    );

    const applyTheme = () => {
      document.documentElement.classList.toggle('dark', nextTheme === 'dark');
      document.documentElement.style.colorScheme = nextTheme;
      setTheme(nextTheme);
    };

    const transition = doc.startViewTransition(applyTheme);
    transition.ready.then(() => {
      const start = `circle(0px at ${x}px ${y}px)`;
      const end = `circle(${endRadius}px at ${x}px ${y}px)`;
      const toDark = nextTheme === 'dark';

      document.documentElement.animate(
        {
          clipPath: toDark ? [end, start] : [start, end],
        },
        {
          duration: 420,
          easing: 'cubic-bezier(0.22, 1, 0.36, 1)',
          pseudoElement: toDark ? '::view-transition-old(root)' : '::view-transition-new(root)',
        },
      );
    }).catch(() => {});
  };

  return (
    <div className="rp-header-inner">
      <div className="rp-header-left">
        <Link href={homeHref} className="rp-brand">
          <img src={withBase('/assets/logo.png')} width={28} height={28} alt="" className="rp-brand-logo" />
          <span className="rp-brand-name">Flock</span>
          <span className="rp-brand-tag">{FLOCK_TAG}</span>
        </Link>
      </div>

      <div className="rp-header-right">
        <button
          type="button"
          className="rp-search-btn"
          onClick={() => setOpenSearch(true)}
          aria-label={isEn ? 'Search docs' : '搜索文档'}
        >
          <Search className="size-3.5 shrink-0" />
          <span className="rp-search-text">{isEn ? 'Search docs…' : '搜索文档…'}</span>
          <kbd className="rp-search-kbd">⌘K</kbd>
        </button>

        <nav className="rp-nav" aria-label={isEn ? 'Main navigation' : '主导航'}>
          {navLinks.map((item) => (
            <Link
              key={item.href}
              href={item.href}
              className={`rp-nav-link${isLinkActive(item.href, pathname) ? ' is-active' : ''}`}
            >
              {item.label}
            </Link>
          ))}
          <a href={withBase('/llms.txt')} className="rp-nav-link rp-nav-mono">
            llms.txt
          </a>
        </nav>

        {!isDocs && (
          <nav className="rp-nav-mobile" aria-label={isEn ? 'Quick links' : '快捷导航'}>
            <Link href={docsHref} className={`rp-nav-link${isLinkActive(docsHref, pathname) ? ' is-active' : ''}`}>
              {isEn ? 'Docs' : '文档'}
            </Link>
            <Link href={dlHref} className={`rp-nav-link${isLinkActive(dlHref, pathname) ? ' is-active' : ''}`}>
              {isEn ? 'DL' : '下载'}
            </Link>
          </nav>
        )}

        <span className="rp-divider" aria-hidden="true" />

        <div className="rp-tools">
          <Link
            href={langHref}
            className="rp-lang-btn"
            aria-label={isEn ? 'Switch to Chinese' : '切换到英文'}
            title={isEn ? '简体中文' : 'English'}
          >
            <Languages className="size-4 shrink-0" />
            <span className="rp-lang-label">{isEn ? '中文' : 'EN'}</span>
          </Link>

          <button
            type="button"
            className="rp-icon-btn"
            onClick={handleToggleTheme}
            aria-label={isEn ? 'Toggle color theme' : '切换深浅色主题'}
            title={isDark ? (isEn ? 'Light mode' : '浅色模式') : isEn ? 'Dark mode' : '深色模式'}
          >
            {isDark ? <Sun className="size-4" /> : <Moon className="size-4" />}
          </button>

          <a
            href={GITHUB_URL}
            target="_blank"
            rel="noreferrer"
            className="rp-icon-btn"
            aria-label="GitHub"
            title="GitHub"
          >
            <GitHubIcon />
          </a>

          {docsControls}
        </div>
      </div>
    </div>
  );
}

export function RspressHeader(props: RspressHeaderProps) {
  return (
    <header className="rp-header">
      <HeaderInner {...props} />
    </header>
  );
}

export function DocsRspressHeader(props: ComponentProps<'header'>) {
  const { slots, props: layoutProps } = useNotebookLayout();
  const sidebarCollapsible = layoutProps.sidebar?.collapsible ?? true;

  const docsControls = slots.sidebar ? (
    <>
      <slots.sidebar.trigger
        className="rp-icon-btn rp-docs-mobile-trigger"
        aria-label="Toggle sidebar"
        title="Sidebar"
      >
        <PanelLeft className="size-4" />
      </slots.sidebar.trigger>
      {sidebarCollapsible && (
        <slots.sidebar.collapseTrigger
          className="rp-icon-btn rp-docs-collapse-trigger"
          aria-label="Collapse sidebar"
          title="Collapse sidebar"
        >
          <PanelLeft className="size-4" />
        </slots.sidebar.collapseTrigger>
      )}
    </>
  ) : null;

  return (
    <header
      id="nd-subnav"
      {...props}
      className={`rp-header rp-header-docs${props.className ? ` ${props.className}` : ''}`}
    >
      <HeaderInner isDocs docsControls={docsControls} />
    </header>
  );
}
