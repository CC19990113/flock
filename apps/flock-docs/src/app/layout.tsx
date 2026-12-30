import type { ReactNode } from 'react';
import { RootProvider } from 'fumadocs-ui/provider/next';
import { StaticSearchDialog } from '@/components/StaticSearchDialog';
import { HARNESSES, withBase } from '@/lib/data';
import './global.css';

export const metadata = {
  title: 'Flock — 本地优先的编码 Agent 协作总线',
  description: `Connect ${HARNESSES.length} coding harnesses over a local-first collaboration bus.`,
  icons: { icon: withBase('/assets/favicon.png') },
};

export default function RootLayout({ children }: { children: ReactNode }) {
  return (
    <html lang="zh-CN" suppressHydrationWarning>
      <body>
        <RootProvider
          search={{
            SearchDialog: StaticSearchDialog,
          }}
        >
          {children}
        </RootProvider>
      </body>
    </html>
  );
}
