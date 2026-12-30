import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { docMarkdown } from '../src/lib/doc-markdown.mjs';

for (const locale of ['zh', 'en']) {
  const body = (slug) => docMarkdown(readFileSync(
    new URL(`../content/docs/${locale}/${slug}.mdx`, import.meta.url), 'utf8',
  ), locale);

  test(`${locale} page Markdown keeps tab contents, links and nested code indentation`, () => {
    const install = body('getting-started/installation');
    assert.doesNotMatch(install, /^---|<\/?(?:TabItem|Tabs|Aside|LinkCard)\b/);
    assert.match(install, /\]\(https?:\/\/[^)]+\/download\/\)/);
    assert.match(install, /Flock_0\.4\.0_arm64\.dmg/);
    assert.match(install, /Flock_0\.4\.0_x64-setup\.exe/);
    assert.match(install, /npm install -g flock-hub\nflock-hub --version/);
    const quickstart = body('getting-started/quickstart');
    const json = quickstart.match(/^```json\n([\s\S]*?)\n```/m)[1];
    assert.equal(json, JSON.stringify(JSON.parse(json), null, 2));
  });
}
