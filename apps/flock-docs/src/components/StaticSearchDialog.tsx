'use client';

import { usePathname } from 'next/navigation';
import { useStaticSearch } from 'fumadocs-core/search/client';
import {
  SearchDialog,
  SearchDialogClose,
  SearchDialogContent,
  SearchDialogHeader,
  SearchDialogIcon,
  SearchDialogInput,
  SearchDialogList,
  SearchDialogOverlay,
} from 'fumadocs-ui/components/dialog/search';
import type { SharedProps } from 'fumadocs-ui/contexts/search';
import { withBase } from '@/lib/data';

function EmptySearchZh() {
  return <p role="status" className="py-8 text-center text-sm text-fd-muted-foreground">未找到相关文档</p>;
}

export function StaticSearchDialog(props: SharedProps) {
  const pathname = usePathname() || '/';
  const isEn = pathname.startsWith('/en') || pathname.startsWith('/docs/en');

  const label = isEn ? 'Search docs' : '搜索文档';
  const close = isEn ? 'Close' : '关闭';
  const search = useStaticSearch({
    from: withBase('/api/search?v=3'),
    tag: isEn ? 'en' : 'zh',
  });

  return (
    <SearchDialog {...search} {...props}>
      <SearchDialogOverlay />
      <SearchDialogContent className="flex max-h-[calc(100dvh-2rem)] flex-col">
        <SearchDialogHeader className="shrink-0">
          <SearchDialogIcon />
          <SearchDialogInput placeholder={label} aria-label={label} />
          <SearchDialogClose className="min-h-11 min-w-11" aria-label={close}>{close}</SearchDialogClose>
        </SearchDialogHeader>
        <SearchDialogList className="flex h-auto min-h-0 flex-col" Empty={isEn ? undefined : EmptySearchZh} />
      </SearchDialogContent>
    </SearchDialog>
  );
}
