// Run after a /flock export. Uses an existing Playwright installation (also via NODE_PATH) and Chrome.
import assert from 'node:assert/strict';
import { statSync } from 'node:fs';
import { createRequire } from 'node:module';
import { resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const { chromium } = createRequire(import.meta.url)('playwright');
const root = fileURLToPath(new URL('../out/', import.meta.url));
const base = 'https://localhost/flock/';

// Send touch input through Chrome so browser panning and pointer cancellation are exercised.
async function swipe(session, x, y, dx, dy) {
  const send = (type, fraction) => session.send('Input.dispatchTouchEvent', {
    type,
    touchPoints: type === 'touchEnd' ? [] : [{ x: x + dx * fraction, y: y + dy * fraction }],
  });
  await send('touchStart', 0);
  for (let i = 1; i <= 10; i++) await send('touchMove', i / 10);
  await send('touchEnd', 1);
}

const browser = await chromium.launch({ channel: 'chrome' });
try {
  const page = await browser.newPage({
    viewport: { width: 320, height: 568 }, isMobile: true, hasTouch: true,
    reducedMotion: 'reduce', colorScheme: 'dark',
  });
  page.setDefaultTimeout(5000);
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.route('**/*', async (route) => {
    const url = new URL(route.request().url());
    if (!url.href.startsWith(base)) return route.abort();
    let file = resolve(root, decodeURIComponent(url.pathname.slice('/flock/'.length)));
    if (file + sep !== root && !file.startsWith(root)) return route.abort();
    const stat = statSync(file, { throwIfNoEntry: false });
    if (!stat) {
      errors.push(url.pathname);
      return route.fulfill({ status: 404, body: 'Missing export' });
    }
    if (stat.isDirectory()) file = resolve(file, 'index.html');
    await route.fulfill({ path: file, contentType: file.endsWith('api/search') ? 'application/json' : undefined });
  });
  await page.addInitScript(() => {
    Object.defineProperty(navigator, 'clipboard', { value: {
      async writeText(text) {
        if (window.denyCopy) throw new DOMException('Denied', 'NotAllowedError');
        window.copied = text;
      },
    } });
  });

  const touch = await page.context().newCDPSession(page);
  for (const en of [false, true]) {
    const docs = base + (en ? 'docs/en/' : 'docs/');
    await page.setViewportSize({ width: 320, height: 568 });
    await page.goto(docs + 'getting-started/installation/');
    await page.locator('html.dark .rp-tools .lucide-sun').waitFor();
    const copy = page.locator('.dp-action-btn');
    await page.evaluate(() => { window.denyCopy = true; });
    await copy.tap();
    const manual = page.locator('.dp-action-bar textarea');
    await manual.waitFor();
    assert.match(await copy.innerText(), en ? /manually/i : /手动/);
    const markdown = await manual.inputValue();
    const title = await page.locator('article h1').innerText();
    assert.ok(markdown.startsWith(`# ${title}\n\n`) && markdown.split(title).length === 2);
    assert.doesNotMatch(markdown, /Copy for Agent|复制本页给 Agent|llms-full\.txt/);
    assert.match(markdown, /npm install -g flock-hub\nflock-hub --version/);
    await manual.tap();
    assert.ok(await manual.evaluate((el) => el.selectionEnd - el.selectionStart === el.value.length));
    await page.evaluate(() => { window.denyCopy = false; });
    await copy.tap();
    await page.waitForFunction(() => !!window.copied);
    assert.equal(await page.evaluate((expected) => window.copied === expected, markdown), true);
    assert.match(await copy.innerText(), en ? /Copied/ : /已复制/);
    assert.equal(await manual.count(), 0);
    console.log('Copy passed', docs);

    await page.setViewportSize(en ? { width: 430, height: 932 } : { width: 320, height: 568 });
    const home = base + (en ? 'en/' : '');
    await page.goto(home);
    await page.locator('.rp-tools .lucide-sun').waitFor();
    const slider = page.getByRole('slider');
    const centerSlider = async () => {
      await slider.evaluate((el) => el.scrollIntoView({ block: 'center', behavior: 'instant' }));
      return slider.boundingBox();
    };
    const start = await centerSlider();
    const top = await page.evaluate(() => scrollY);
    await swipe(touch, start.x + 40, start.y + start.height / 2, 3, -120);
    await page.waitForFunction((before) => scrollY > before + 30, top);
    assert.equal(page.url(), home);
    assert.equal(await slider.getAttribute('aria-valuenow'), '0');
    const track = await centerSlider();
    await swipe(touch, track.x + 40, track.y + track.height / 2, track.width - 70, 0);
    await page.waitForURL(docs);

    await page.locator('.rp-docs-mobile-trigger').tap();
    const drawer = page.locator('#nd-sidebar-mobile[data-state=open]');
    const first = drawer.locator('a').first();
    await drawer.evaluate(async (el) => { await Promise.all(el.getAnimations().map((a) => a.finished)); });
    const before = await first.boundingBox();
    await swipe(touch, before.x + 90, 360, 0, -200);
    await page.waitForFunction(({ link, y }) => link.getBoundingClientRect().y < y - 40,
      { link: await first.elementHandle(), y: before.y });
    await drawer.locator('a[href$="/tools/schedules-and-approvals/"]').tap();
    await page.waitForURL(docs + 'tools/schedules-and-approvals/');
    await page.locator('#nd-sidebar-mobile').waitFor({ state: 'hidden' });

    const block = page.locator('article pre').first().locator('..');
    await block.evaluate((el) => el.scrollIntoView({ block: 'center', behavior: 'instant' }));
    const code = await block.boundingBox();
    await swipe(touch, code.x + code.width - 40, code.y + code.height / 2, -140, 0);
    await page.waitForFunction((el) => el.scrollLeft > 20, await block.elementHandle());
    assert.ok(await page.evaluate(() => scrollX === 0 && document.documentElement.scrollWidth <= innerWidth));
    const scrollBefore = await page.evaluate(() => scrollY);
    await swipe(touch, code.x + 90, code.y + code.height / 2, 0, -110);
    await page.waitForFunction((before) => scrollY > before + 30, scrollBefore);
    console.log('Touch passed', docs);
  }
  for (const [width, height] of [[568, 320], [844, 390], [320, 568], [390, 260]]) {
    await page.setViewportSize({ width, height });
    const en = width !== 320;
    await page.goto(base + (en ? 'docs/en/' : 'docs/'));
    await page.locator('.rp-tools .lucide-sun').waitFor();
    await page.locator('.rp-search-btn').tap();
    const dialog = page.getByRole('dialog');
    await dialog.evaluate(async (el) => { await Promise.all(el.getAnimations().map((a) => a.finished)); });
    await page.getByRole('combobox').fill('flock');
    const list = page.getByRole('listbox');
    await list.waitFor();
    await page.waitForFunction(() => {
      const el = document.querySelector('[role=listbox]');
      return el && el.scrollHeight > el.clientHeight && el.parentElement.clientHeight + 1 >= el.clientHeight;
    });
    const box = await dialog.boundingBox();
    assert.ok(box.y + box.height <= height, `Search extends to ${box.y + box.height} at ${width}×${height}`);
    const bounds = await list.boundingBox();
    await swipe(touch, bounds.x + 100, bounds.y + bounds.height - 15, 0, -100);
    await page.waitForFunction(() => document.querySelector('[role=listbox]').scrollTop > 20);
    await list.evaluate((el) => { el.scrollTop = el.scrollHeight; });
    const last = await page.getByRole('option').last().boundingBox();
    assert.ok(last.y + last.height <= height);
    await page.getByRole('combobox').fill('nosuchflockdocument');
    await dialog.getByText(en ? 'No results found' : '未找到相关文档').waitFor();
    await dialog.getByRole('button', { name: en ? 'Close' : '关闭' }).tap();
    await dialog.waitFor({ state: 'hidden' });
    console.log('Search passed', width, height);
  }
  await page.goto(base + 'docs/en/harnesses/overview/');
  await page.locator('.rp-tools .lucide-sun').waitFor();
  await page.locator('.dp-action-btn').tap();
  await page.waitForFunction(() => !!window.copied);
  assert.ok(await page.locator('.dp-harness-meta dd code').evaluateAll(
    (fields) => fields.length > 0 && fields.every((el) => window.copied.includes(el.innerText)),
  ), 'Copy must include aliases and local paths');
  await page.setViewportSize({ width: 844, height: 390 });
  assert.ok(await page.locator('article a > p.truncate').evaluateAll(
    (items) => items.length > 0 && items.every((el) => el.scrollWidth <= el.clientWidth + 1),
  ), 'Landscape navigation descriptions must wrap');
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
