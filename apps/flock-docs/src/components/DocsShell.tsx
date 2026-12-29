'use client';

import type { ReactNode } from 'react';
import { usePathname } from 'next/navigation';
import type * as PageTree from 'fumadocs-core/page-tree';
import { DocsLayout } from 'fumadocs-ui/layouts/notebook';
import { DocsRspressHeader } from '@/components/RspressHeader';

export function DocsShell({
  zhTree,
  enTree,
  children,
}: {
  zhTree: PageTree.Root;
  enTree: PageTree.Root;
  children: ReactNode;
}) {
  const pathname = usePathname() || '/docs/';
  const isEn = pathname.startsWith('/docs/en');

  return (
    <DocsLayout
      key={isEn ? 'en' : 'zh'}
      tree={isEn ? enTree : zhTree}
      nav={{ mode: 'top' }}
      sidebar={{ collapsible: true }}
      slots={{ header: DocsRspressHeader }}
    >
      {children}
    </DocsLayout>
  );
}
