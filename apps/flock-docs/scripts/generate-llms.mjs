import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { docMarkdown, toAbs } from '../src/lib/doc-markdown.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(__dirname, '..');
const docsRoot = path.join(root, 'content/docs');
const publicDir = path.join(root, 'public');
const MODULES = [
  { id: 'getting-started', zhTitle: '快速开始', enTitle: 'Getting Started' },
  { id: 'harnesses', zhTitle: '支持的客户端与模型生态', enTitle: 'Supported Harnesses & Models' },
  { id: 'tools', zhTitle: '内置 MCP 工具', enTitle: 'Built-in MCP Tools' },
  { id: 'memory', zhTitle: '记忆与跨端检索', enTitle: 'Memory & Retrieval' },
  { id: 'cli', zhTitle: 'CLI 命令手册', enTitle: 'CLI Reference' },
  { id: 'federation', zhTitle: '跨机联邦与安全', enTitle: 'Federation & Security' },
];

function parseMdx(filePath, locale) {
  const raw = fs.readFileSync(filePath, 'utf8');
  const match = raw.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n/);
  const fm = {};
  if (match) {
    for (const line of match[1].split(/\r?\n/)) {
      const m = line.match(/^(\w+):\s*(.+)$/);
      if (m) {
        fm[m[1]] = m[2].trim().replace(/^["']|["']$/g, '');
      }
    }
  }
  return { title: fm.title || path.basename(filePath, '.mdx'), description: fm.description || '', body: docMarkdown(raw, locale) };
}

function collectLocale(locale) {
  const baseDir = path.join(docsRoot, locale);
  const urlBase = locale === 'zh' ? '/docs' : '/docs/en';
  const sections = [];

  const rootIndex = path.join(baseDir, 'index.mdx');
  if (fs.existsSync(rootIndex)) {
    sections.push({
      heading: locale === 'zh' ? '总览' : 'Overview',
      pages: [{ url: `${urlBase}/`, ...parseMdx(rootIndex, locale) }],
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
        pages.push({ url: `${urlBase}/${mod.id}/${slug}/`, ...parseMdx(fp, locale) });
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
  '> Local-first, zero-interference collaboration bus for coding agents (stable release v0.4.0).',
  '',
  'Flock connects 10 coding harnesses (Antigravity, DSH Desktop, ChatGPT/Codex, Claude, Grok Build/Cursor, CodeBuddy CN, ZCode, Qoder, Kimi Code, Pi) over a local bus without modifying models, providers, proxies, presets, or API keys.',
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
  '> Local-first, zero-interference collaboration bus for coding agents (stable release v0.4.0).',
  '',
];

for (const [label, sections] of [
  ['简体中文', zhSections],
  ['English', enSections],
]) {
  fullLines.push(`# ${label}`, '');
  for (const sec of sections) {
    for (const p of sec.pages) {
      fullLines.push(`---\n\n## ${p.title} (${toAbs(p.url)})\n`, p.description ? `> ${p.description}\n` : '', p.body, '');
    }
  }
}

fs.mkdirSync(publicDir, { recursive: true });
fs.writeFileSync(path.join(publicDir, 'llms.txt'), indexLines.join('\n'), 'utf8');
fs.writeFileSync(path.join(publicDir, 'llms-full.txt'), fullLines.join('\n'), 'utf8');
console.log(`[generate-llms] Generated llms.txt & llms-full.txt (${zhCount} ZH + ${enCount} EN = ${zhCount + enCount} pages).`);
