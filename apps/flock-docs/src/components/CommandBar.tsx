'use client';

import { useEffect, useState } from 'react';

export function CommandBar({ command, isEn }: { command: string; isEn: boolean }) {
  const [status, setStatus] = useState<'idle' | 'copied' | 'failed'>('idle');

  useEffect(() => {
    if (status === 'idle') return;
    const timer = window.setTimeout(() => setStatus('idle'), 2500);
    return () => window.clearTimeout(timer);
  }, [status]);

  async function copy() {
    try {
      await navigator.clipboard.writeText(command);
      setStatus('copied');
    } catch {
      setStatus('failed');
    }
  }

  const labels = isEn
    ? { idle: 'Copy', copied: 'Copied', failed: 'Select and copy manually' }
    : { idle: '复制', copied: '已复制', failed: '请选中命令手动复制' };

  return (
    <div className="fb-code-bar">
      <pre><code>{command}</code></pre>
      <button type="button" className="fb-copy-btn" onClick={copy} aria-live="polite">
        {labels[status]}
      </button>
    </div>
  );
}
