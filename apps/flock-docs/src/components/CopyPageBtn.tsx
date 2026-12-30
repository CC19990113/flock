'use client';

import { useEffect, useState } from 'react';
import { Check, Copy, FileText, Sparkles } from 'lucide-react';
import { withBase } from '@/lib/data';

export function CopyPageBtn({ markdown, isEn }: { markdown: string; isEn: boolean }) {
  const [status, setStatus] = useState<'idle' | 'copying' | 'copied' | 'failed'>('idle');
  const labels = isEn
    ? { idle: 'Copy for Agent', copying: 'Copying…', copied: 'Copied!', failed: 'Copy manually below' }
    : { idle: '复制本页给 Agent', copying: '复制中…', copied: '已复制', failed: '请在下方手动复制' };

  useEffect(() => {
    if (status !== 'copied') return;
    const timer = window.setTimeout(() => setStatus('idle'), 2500);
    return () => window.clearTimeout(timer);
  }, [status]);

  const handleCopy = async () => {
    setStatus('copying');
    try {
      await navigator.clipboard.writeText(markdown);
      setStatus('copied');
    } catch {
      setStatus('failed');
    }
  };

  return (
    <div className="dp-action-bar">
      <button type="button" onClick={handleCopy} disabled={status === 'copying'} className="dp-action-btn" aria-live="polite">
        {status === 'copied' ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
        <span>{labels[status]}</span>
      </button>
      <a href={withBase('/llms.txt')} className="dp-action-link">
        <FileText className="size-3.5" />
        <span>llms.txt</span>
      </a>
      <a href={withBase('/llms-full.txt')} className="dp-action-link">
        <Sparkles className="size-3.5" />
        <span>llms-full.txt</span>
      </a>
      {status === 'failed' && (
        <textarea
          className="w-full min-w-0 rounded-lg border bg-fd-card p-3 font-mono text-base"
          rows={5}
          aria-label={labels.failed}
          readOnly
          value={markdown}
          onFocus={(event) => event.currentTarget.select()}
        />
      )}
    </div>
  );
}
