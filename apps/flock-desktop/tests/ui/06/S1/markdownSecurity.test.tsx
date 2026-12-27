import { existsSync } from "node:fs";
import { chromium } from "@playwright/test";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { MarkdownLite } from "../../../../src/components/memory/MarkdownLite";

const links = [
  "javascript:alert(1)", "vbscript:msgbox(1)", "data:text/html,<script>alert(1)</script>",
  "  JaVaScRiPt:alert(1)", "java\tscript:alert(1)", "java\nscript:alert(1)",
  "java&#x73;cript&#58;alert(1)", "javascript&colon;alert(1)", "&#106;avascript:alert(1)",
].map(url => "[open](" + url + ")");

const html = [
  "<script>alert(1)</script>", "<img src=x onerror=alert(1)>", "<svg onload=alert(1)>",
  '<iframe src="javascript:alert(1)"></iframe>', '<a href="https://evil.example" onclick="alert(1)">x</a>',
  '"><input autofocus onfocus=alert(1)>', '</code></pre><svg><a href="javascript:alert(1)">x</a></svg>',
];

function render(text: string, highlightTerms?: string[]) {
  return renderToStaticMarkup(<MarkdownLite text={text} highlightTerms={highlightTerms} />);
}

function tags(markup: string) {
  return markup.match(/<[^>]+>/g);
}

const attack = html.join(" ") + " " + links[0];
const mixed = [
  ["# " + attack, "# safe"],
  ["**" + attack + "**", "**safe**"],
  ["`" + attack + "`", "`safe`"],
  ["- " + attack, "- safe"],
  ["> " + attack, "> safe"],
  ["```html\n" + attack + "\n```", "```html\nsafe\n```"],
];

describe("MarkdownLite untrusted text", () => {
  it.each([...links, ...html])("keeps %s in a plain text node", text => {
    const markup = render(text);
    expect(tags(markup)).toEqual(tags(render("safe")));
    expect(markup).not.toContain("<script");
    if (text.includes("<")) expect(markup).toContain("&lt;");
    if (text.includes("&")) expect(markup).toContain("&amp;");
  });

  it.each(mixed)("does not change elements or attributes inside %s", (text, safe) => {
    expect(tags(render(text))).toEqual(tags(render(safe)));
  });

  it("escapes literal highlighter terms and the over-budget fallback", () => {
    const marked = render(attack, ["<svg", "onerror", "(.*)+", "javascript:"]);
    expect(marked).toContain('<mark class="sg-highlight">&lt;svg</mark>');
    expect(tags(marked)?.filter(tag => !tag.includes("mark"))).toEqual(tags(render("safe")));
    expect(tags(render("**x".repeat(70_000) + attack))).toEqual(tags(render("safe")));
  });

  // Vitest runs in Node. Use a detached, inert template for a real browser parse when
  // Playwright's Chromium or the same Chrome channel used by the desktop suite is installed.
  const chrome = process.platform === "win32" &&
    existsSync("C:/Program Files/Google/Chrome/Application/chrome.exe");
  const channel = process.env.FLOCK_UI_CHANNEL || (chrome ? "chrome" : undefined);
  it.runIf(!!channel || existsSync(chromium.executablePath()))("preserves text in the browser DOM without executable markup", async () => {
    const browser = await chromium.launch({ channel });
    try {
      const page = await browser.newPage({ offline: true, serviceWorkers: "block" });
      const cases = [...links, ...html, ...mixed.map(([text]) => text), attack];
      const results = await page.evaluate(({ markup, control }) => {
        function parse(source: string) {
          const template = document.createElement("template");
          template.innerHTML = source;
          return template.content;
        }
        const copyIcon = parse(control).querySelector(".gm-md-code-copy > svg")!.outerHTML;
        return markup.map(source => {
          const root = parse(source);
          const bad = [...root.querySelectorAll("*")].some(el => [...el.attributes].some(attr =>
            /^on/i.test(attr.name) || /^(?:href|src|srcdoc|xlink:href)$/i.test(attr.name),
          ));
          // Only the exact built-in copy icon from a benign fence may be present.
          const icon = root.querySelector(".gm-md-code-copy > svg");
          if (icon?.outerHTML === copyIcon) icon.remove();
          return {
            bad, text: root.textContent,
            executable: !!root.querySelector("script,iframe,svg,img,a,object,embed,input,style,link"),
          };
        });
      }, {
        markup: cases.map((text, i) => render(text, i === cases.length - 1 ? ["<svg", "onclick"] : [])),
        control: render("```html\nsafe\n```"),
      });
      results.forEach(({ text, bad, executable }, i) => {
        expect(bad || executable).toBe(false);
        expect(text).toContain(i < links.length + html.length ? cases[i] : attack);
      });
    } finally {
      await browser.close();
    }
  }, 15_000);

  it.each(["**", "__", "`", "["])("bounds work for repeated unmatched %s", marker => {
    // Stay below the plain-text fallback. Newlines keep the inline openers unmatched.
    const line = marker + "unclosed\n";
    const input = line.repeat(Math.floor(199_999 / line.length));
    const singleLine = "x" + marker.repeat(Math.floor(199_998 / marker.length)) + "x";
    const start = performance.now();
    const output = [render(input), render(singleLine)];
    const elapsed = performance.now() - start;
    expect(output[0]).toContain(input.trimEnd());
    expect(output[1]).toContain(singleLine);
    expect(elapsed).toBeLessThan(1000);
  });
});
