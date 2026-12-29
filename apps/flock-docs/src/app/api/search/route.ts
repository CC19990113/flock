import { zhSource, enSource } from '@/lib/source';
import { createSearchAPI } from 'fumadocs-core/search/server';

export const revalidate = false;

function cleanText(text: string): string {
  return text
    .replace(/\b(?:linkcard|card|cardgrid|aside|badge|toolbadge|steps|tabs|tabitem|harnessmatrix)\b\s*/gi, '')
    .replace(/\b(?:title|description|href|icon|type|name|badge|gate|locale|variant)\s*:\s*/gi, '')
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
      .filter((c) => !/^(linkcard|harnessmatrix|cardgrid|toolbadge)\b/i.test(c.content.trim()))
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
