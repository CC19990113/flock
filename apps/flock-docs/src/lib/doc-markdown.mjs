const SITE_URL = (process.env.SITE_URL || 'https://cc19990113.github.io/flock').replace(/\/+$/, '');
export const toAbs = (p) => (p.startsWith('/') ? `${SITE_URL}${p}` : p);

export function docMarkdown(raw, locale, harnesses = []) {
  const body = raw.replace(/\r\n/g, '\n').replace(/^---\n[\s\S]*?\n---\n/, '');
  const zh = locale === 'zh';
  return body
    .replace(/<HarnessMatrix[^>]*\/>/g, () => {
      if (!harnesses.length) {
        return zh
          ? '[查看客户端配置和会话路径](/docs/harnesses/overview/)'
          : '[View client configuration and session paths](/docs/en/harnesses/overview/)';
      }
      return harnesses.map((h) => [
        `### ${h.name} (\`${h.peerId}\`, ${h.inboundMode})`,
        zh ? h.zhDetail : h.enDetail,
        ...(h.alias ? [`- ${zh ? '别名' : 'Alias'}: \`${h.alias}\``] : []),
        `- ${zh ? '配置' : 'Config'}: \`${h.configPath}\``,
        `- ${zh ? '会话' : 'Sessions'}: \`${h.sessionPath}\``,
      ].join('\n')).join('\n\n');
    })
    .replace(/<div className="dp-tool-index">([\s\S]*?)<\/div>/g, '$1')
    .replace(/<ToolBadge\s+name="([^"]+)"([^>]*)\/>/g, (_, name, props) =>
      [`### \`${name}\``, ...Array.from(props.matchAll(/(?:badge|gate)="([^"]+)"/g), ([, text]) => text)].join(' · '))
    .replace(/<Badge\s+text="([^"]+)"[^>]*\/>/g, '`[$1]`')
    .replace(/<LinkCard\s+title="([^"]+)"\s+description="([^"]+)"\s+href="([^"]+)"\s*\/>/g, '- [$1]($3): $2')
    .replace(/<Card\s+title="([^"]+)">([\s\S]*?)<\/Card>/g, '- **$1**: $2')
    // Unindent outer steps before their tabs so nested JSON retains its own spacing.
    .replace(/<Steps>([\s\S]*?)<\/Steps>/g, (_, steps) => steps.replace(/^ {6}/gm, ''))
    .replace(/^([ \t]*)<TabItem\s+label="([^"]+)">\n([\s\S]*?)^\1<\/TabItem>/gm,
      (_, indent, label, content) => {
        const padding = new RegExp(`^ {0,${indent.length + 2}}`, 'gm');
        return `\n#### ${label}\n\n${content.replace(padding, '')}`;
      })
    .replace(/<Aside[^>]*title="([^"]+)"[^>]*>/g, '\n> **$1**\n')
    .replace(/<\/?(?:CardGrid|Tabs|TabItem|Aside|ol|li|strong)\b[^>]*>/g, '')
    .replace(/\]\((\/(?!\/)[^)]+)\)/g, (_, href) => `](${toAbs(href)})`)
    .replace(/^[ \t]+$/gm, '')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}
