import type { ReactNode } from 'react';
import { zhSource, enSource } from '@/lib/source';
import { DocsShell } from '@/components/DocsShell';

export default function Layout({ children }: { children: ReactNode }) {
  return (
    <DocsShell zhTree={zhSource.pageTree} enTree={enSource.pageTree}>
      {children}
    </DocsShell>
  );
}
