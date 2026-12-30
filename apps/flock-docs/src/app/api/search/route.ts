import { zhSource, enSource } from '@/lib/source';
import { createSearchAPI } from 'fumadocs-core/search/server';

export const revalidate = false;

function cleanText(text: string): string {
  // The MDX index includes self-closing components and one Markdown table per row.
  const content = text.replace(/<(?:LinkCard|Badge|ToolBadge|HarnessMatrix)\b([^>]*)\/>/g,
    (_, props: string) => Array.from(
      props.matchAll(/\b(?:name|text|title|description|badge|gate)="([^"]+)"/g),
      ([, value]) => value,
    ).join(' · '),
  ).trim();
  const row = content.match(/^\|.*?\|\s*\|[-:| \t]+\|\s*\|(.+)\|$/s);
  return (row ? row[1].replace(/\s+\|\s+/g, ' · ') : content)
    .replace(/\s+/g, ' ')
    .trim();
}

function sanitizeStructured(sd: {
  headings: Array<{ id: string; content: string }>;
  contents: Array<{ heading: string | undefined; content: string }>;
}) {
  return {
    headings: sd.headings.map((h) => ({ ...h, content: cleanText(h.content) })).filter((h) => h.content.length > 0),
    contents: sd.contents
      .map((c) => ({ heading: c.heading, content: cleanText(c.content) }))
      .filter((c) => c.content.length > 0),
  };
}

const zhIndexes = zhSource.getPages().map((page) => ({
  id: page.url,
  title: page.data.title,
  description: page.data.description,
  url: page.url,
  tag: 'zh',
  structuredData: sanitizeStructured(page.data.structuredData),
}));

const enIndexes = enSource.getPages().map((page) => ({
  id: page.url,
  title: page.data.title,
  description: page.data.description,
  url: page.url,
  tag: 'en',
  structuredData: sanitizeStructured(page.data.structuredData),
}));

export const { staticGET: GET } = createSearchAPI('advanced', {
  indexes: [...zhIndexes, ...enIndexes],
});
