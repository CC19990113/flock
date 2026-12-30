import Link from 'next/link';
import { FLOCK_TAG, FLOCK_VERSION, RELEASE_URL, GITHUB_URL, NPM_URL } from '@/lib/data';
import { CommandBar } from './CommandBar';
import { RspressHeader } from './RspressHeader';
import { SiteFooter } from './SiteFooter';

const dlBase = `${GITHUB_URL}/releases/download/${FLOCK_TAG}`;
const platforms = [
  {
    name: 'macOS', arch: 'Apple Silicon · arm64',
    files: [
      ['Desktop DMG', `Flock_${FLOCK_VERSION}_arm64.dmg`],
      ['CLI tar.gz', `flock-${FLOCK_TAG}-aarch64-apple-darwin.tar.gz`],
    ],
  },
  {
    name: 'macOS', arch: 'Intel · x64',
    files: [
      ['Desktop DMG', `Flock_${FLOCK_VERSION}_x86_64.dmg`],
      ['CLI tar.gz', `flock-${FLOCK_TAG}-x86_64-apple-darwin.tar.gz`],
    ],
  },
  {
    name: 'Windows', arch: 'x64',
    files: [
      ['NSIS Setup', `Flock_${FLOCK_VERSION}_x64-setup.exe`],
      ['MSI Installer', `Flock_${FLOCK_VERSION}_x64_en-US.msi`],
      ['CLI zip', `flock-${FLOCK_TAG}-x86_64-pc-windows-msvc.zip`],
    ],
  },
  {
    name: 'Linux', arch: 'x64 · arm64',
    files: [
      ['CLI x64', `flock-${FLOCK_TAG}-x86_64-unknown-linux-gnu.tar.gz`],
      ['CLI arm64', `flock-${FLOCK_TAG}-aarch64-unknown-linux-gnu.tar.gz`],
    ],
  },
] as const;

export function FlockDownload({ locale }: { locale: 'zh' | 'en' }) {
  const isEn = locale === 'en';
  const docs = isEn ? '/docs/en' : '/docs';
  const notes = {
    macOS: isEn ? 'Ad-hoc signed. Apple has not notarized these files.' : '采用 ad-hoc 签名，未经 Apple 公证。',
    Windows: isEn ? 'Unsigned installers. Check the SHA-256 before opening.' : '安装包未签名，请先核对 SHA-256。',
    Linux: isEn ? 'CLI archives for Linux servers, WSL and CI.' : '适用于 Linux 服务器、WSL 和 CI 的命令行压缩包。',
  };

  return (
    <div className="fb-page">
      <RspressHeader locale={locale} />
      <main>
        <section className="fb-wrap fb-hero">
          <div className="fb-badges">
            <span className="fb-status-pill"><span className="fb-live-dot" />{isEn ? 'Stable' : '稳定版'} {FLOCK_TAG}</span>
          </div>
          <h1 className="fb-h1">{isEn ? 'Download Flock' : '下载 Flock'}</h1>
          <p className="fb-sub">
            {isEn
              ? 'Choose the desktop app for macOS or Windows, or a standalone CLI for your computer’s processor.'
              : 'macOS 和 Windows 可安装桌面端。使用终端或 Linux 时，请按电脑的处理器架构选择独立 CLI。'}
          </p>
          <div className="fb-cta-row">
            <Link className="fb-btn fb-btn-primary" href={`${docs}/getting-started/installation/`}>{isEn ? 'Install guide' : '安装与校验'}</Link>
            <a className="fb-btn" href={RELEASE_URL} target="_blank" rel="noreferrer">{isEn ? 'All files ↗' : '全部文件 ↗'}</a>
          </div>
        </section>

        <div className="fb-wrap fb-grid-2">
          {platforms.map(({ name, arch, files }) => (
            <section key={name + arch} className="fb-card fb-download">
              <div className="fb-download-heading">
                <h2>{name}</h2>
                <span className="bus-tag">{arch}</span>
              </div>
              <p>{notes[name]}</p>
              <div className="fb-download-actions">
                {files.map(([label, file], i) => (
                  <a key={file} className={i === 0 ? 'fb-btn fb-btn-primary' : 'fb-btn'}
                    aria-label={`${label} · ${name} ${arch}`} href={`${dlBase}/${file}`}>
                    {label} ↓
                  </a>
                ))}
              </div>
            </section>
          ))}
        </div>

        <div className="fb-wrap fb-section fb-download-steps">
          <section className="fb-card fb-download">
            <div className="fb-download-heading">
              <h2>{isEn ? 'Verify your download' : '校验下载文件'}</h2>
              <a className="fb-btn" href={`${dlBase}/SHA256SUMS.txt`}>SHA256SUMS.txt ↓</a>
            </div>
            <p>{isEn
              ? 'In your download folder, compare the file’s SHA-256 with its entry in the manifest. Stop if the name is missing or the values differ.'
              : '在下载目录中计算文件的 SHA-256，与清单中同名文件的值比对。找不到文件名或结果不一致时请停止安装。'}</p>
            <CommandBar isEn={isEn} command={`curl -fsSLO ${dlBase}/SHA256SUMS.txt`} />
            <Link href={`${docs}/getting-started/installation/`}>{isEn ? 'Check a file on your platform →' : '查看各系统校验命令 →'}</Link>
          </section>

          <section className="fb-card fb-download">
            <div className="fb-download-heading">
              <h2>{isEn ? 'Install the CLI with npm' : '通过 npm 安装 CLI'}</h2>
              <a className="fb-btn" href={NPM_URL} target="_blank" rel="noreferrer">npm · flock-hub ↗</a>
            </div>
            <p>{isEn
              ? `The npm package can lag behind GitHub. Check its version first. For ${FLOCK_TAG}, use the archives above.`
              : `npm 包可能晚于 GitHub 发布。先查看包版本，如需 ${FLOCK_TAG}，请使用上方的独立 CLI 压缩包。`}</p>
            <CommandBar isEn={isEn} command="npm view flock-hub version" />
            <p>{isEn ? 'If the version fits your project, run' : '确认版本合适后运行'} <code>npm install -g flock-hub</code></p>
            <Link href={`${docs}/getting-started/quickstart/`}>{isEn ? 'Connect your first client →' : '接入第一个客户端 →'}</Link>
          </section>
        </div>
      </main>
      <SiteFooter locale={locale} />
    </div>
  );
}
