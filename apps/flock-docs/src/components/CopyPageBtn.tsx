'use client';

import React, { useState } from 'react';
import { Check, Copy, FileText, Sparkles } from 'lucide-react';
import { withBase } from '@/lib/data';

export function CopyPageBtn({ title, isEn }: { title: string; isEn: boolean }) {
  const [copied, setCopied] = useState(false);

  const handleCopy = async () => {
    const article = document.querySelector('article');
    const content = article?.textContent?.trim() || '';
    try {
      await navigator.clipboard.writeText(`# ${title}\n\n${content}`);
    } catch {}
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1600);
  };

  return (
    <div className="dp-action-bar">
      <button type="button" onClick={handleCopy} className="dp-action-btn">
        {copied ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
        <span>{copied ? (isEn ? 'Copied!' : '已复制') : (isEn ? 'Copy for Agent' : '复制本页给 Agent')}</span>
      </button>
      <a href={withBase('/llms.txt')} className="dp-action-link">
        <FileText className="size-3.5" />
        <span>llms.txt</span>
      </a>
      <a href={withBase('/llms-full.txt')} className="dp-action-link">
        <Sparkles className="size-3.5" />
        <span>llms-full.txt</span>
      </a>
    </div>
  );
}
