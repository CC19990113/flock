import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(__dirname, '..');
const docsRoot = path.join(root, 'content/docs');
const publicDir = path.join(root, 'public');
const SITE_URL = (process.env.SITE_URL || 'https://cc19990113.github.io/flock').replace(/\/+$/, '');
const toAbs = (p) => (p.startsWith('/') ? `${SITE_URL}${p}` : p);

const MODULES = [
  { id: 'getting-started', zhTitle: '快速开始', enTitle: 'Getting Started' },
  { id: 'harnesses', zhTitle: '支持的客户端与模型生态', enTitle: 'Supported Harnesses & Models' },
  { id: 'tools', zhTitle: '内置 MCP 工具', enTitle: 'Built-in MCP Tools' },
  { id: 'memory', zhTitle: '记忆与跨端检索', enTitle: 'Memory & Retrieval' },
  { id: 'cli', zhTitle: 'CLI 命令手册', enTitle: 'CLI Reference' },
  { id: 'federation', zhTitle: '跨机联邦与安全', enTitle: 'Federation & Security' },
];

function parseMdx(filePath) {
  const raw = fs.readFileSync(filePath, 'utf8');
  const match = raw.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n([\s\S]*)$/);
  const fm = {};
  let body = raw;
  if (match) {
    body = match[2];
    for (const line of match[1].split(/\r?\n/)) {
      const m = line.match(/^(\w+):\s*(.+)$/);
      if (m) {
        fm[m[1]] = m[2].trim().replace(/^["']|["']$/g, '');
      }
    }
  }
  const cleanBody = body
    .replace(/<HarnessMatrix[^>]*\/>/g, '_(See the 9-harness matrix on the web docs: Antigravity, DSH Desktop, ChatGPT/Codex, Claude, Grok Build/Cursor, CodeBuddy CN, ZCode, Qoder, Kimi Code.)_')
    .replace(/<ToolBadge\s+name="([^"]+)"[^>]*\/>/g, '### `$1`')
    .replace(/<Badge\s+text="([^"]+)"[^>]*\/>/g, '`[$1]`')
    .replace(/<LinkCard\s+title="([^"]+)"\s+description="([^"]+)"\s+href="([^"]+)"\s*\/>/g, '- [$1]($3): $2')
    .replace(/<Card\s+title="([^"]+)">([\s\S]*?)<\/Card>/g, '- **$1**: $2')
    .replace(/<TabItem\s+label="([^"]+)">/g, '\n#### $1\n')
    .replace(/<Aside[^>]*title="([^"]+)"[^>]*>/g, '\n> **$1**\n')
    .replace(/<\/?(?:CardGrid|Steps|Tabs|TabItem|Aside|ol|li|strong)[^>]*>/g, '')
    .replace(/\n{3,}/g, '\n\n')
    .trim();

  return { title: fm.title || path.basename(filePath, '.mdx'), description: fm.description || '', body: cleanBody };
}

function collectLocale(locale) {
  const baseDir = path.join(docsRoot, locale);
  const urlBase = locale === 'zh' ? '/docs' : '/docs/en';
  const sections = [];

  const rootIndex = path.join(baseDir, 'index.mdx');
  if (fs.existsSync(rootIndex)) {
    sections.push({
      heading: locale === 'zh' ? '总览' : 'Overview',
      pages: [{ url: `${urlBase}/`, ...parseMdx(rootIndex) }],
    });
  }

  for (const mod of MODULES) {
    const modDir = path.join(baseDir, mod.id);
    const metaPath = path.join(modDir, 'meta.json');
    if (!fs.existsSync(metaPath)) continue;
    const meta = JSON.parse(fs.readFileSync(metaPath, 'utf8'));
    const pages = [];
    for (const slug of meta.pages || []) {
      const fp = path.join(modDir, `${slug}.mdx`);
      if (fs.existsSync(fp)) {
        pages.push({ url: `${urlBase}/${mod.id}/${slug}/`, ...parseMdx(fp) });
      }
    }
    sections.push({
      heading: locale === 'zh' ? mod.zhTitle : mod.enTitle,
      pages,
    });
  }
  return sections;
}

const zhSections = collectLocale('zh');
const enSections = collectLocale('en');

const zhCount = zhSections.reduce((n, s) => n + s.pages.length, 0);
const enCount = enSections.reduce((n, s) => n + s.pages.length, 0);

const indexLines = [
  '# Flock',
  '',
  '> Local-first, zero-interference collaboration bus for coding agents (pre-release v0.4.0-beta.6; stable release v0.3.6).',
  '',
  'Flock connects 9 coding harnesses (Antigravity, DSH Desktop, ChatGPT/Codex, Claude, Grok Build/Cursor, CodeBuddy CN, ZCode, Qoder, Kimi Code) over a local bus without modifying models, providers, proxies, presets, or API keys.',
  '',
  '- Repository: https://github.com/CC19990113/flock',
  `- Full Markdown Bundle: ${toAbs('/llms-full.txt')}`,
  `- Download & Checksums: ${toAbs('/download/')}`,
  '',
  `## 文档 (简体中文 · ${zhCount} 篇)`,
  '',
];

for (const sec of zhSections) {
  indexLines.push(`### ${sec.heading}`);
  for (const p of sec.pages) {
    indexLines.push(`- [${p.title}](${toAbs(p.url)}): ${p.description}`);
  }
  indexLines.push('');
}

indexLines.push(`## Documentation (English · ${enCount} pages)`, '');
for (const sec of enSections) {
  indexLines.push(`### ${sec.heading}`);
  for (const p of sec.pages) {
    indexLines.push(`- [${p.title}](${toAbs(p.url)}): ${p.description}`);
  }
  indexLines.push('');
}

const fullLines = [
  '# Flock — Full Documentation Bundle',
  '',
  '> Local-first, zero-interference collaboration bus for coding agents (v0.4.0-beta.6 pre-release / v0.3.6 stable).',
  '',
];

for (const [label, sections] of [
  ['简体中文', zhSections],
  ['English', enSections],
]) {
  fullLines.push(`# ${label}`, '');
  for (const sec of sections) {
    for (const p of sec.pages) {
      fullLines.push(`---\n\n## ${p.title} (${p.url})\n`, p.description ? `> ${p.description}\n` : '', p.body, '');
    }
  }
}

fs.mkdirSync(publicDir, { recursive: true });
fs.writeFileSync(path.join(publicDir, 'llms.txt'), indexLines.join('\n'), 'utf8');
fs.writeFileSync(path.join(publicDir, 'llms-full.txt'), fullLines.join('\n'), 'utf8');
console.log(`[generate-llms] Generated llms.txt & llms-full.txt (${zhCount} ZH + ${enCount} EN = ${zhCount + enCount} pages).`);
