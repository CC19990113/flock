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

export function StaticSearchDialog(props: SharedProps) {
  const pathname = usePathname() || '/';
  const isEn = pathname.startsWith('/en') || pathname.startsWith('/docs/en');

  const search = useStaticSearch({
    from: withBase('/api/search?v=2'),
    tag: isEn ? 'en' : 'zh',
  });

  return (
    <SearchDialog {...search} {...props}>
      <SearchDialogOverlay />
      <SearchDialogContent>
        <SearchDialogHeader>
          <SearchDialogIcon />
          <SearchDialogInput />
          <SearchDialogClose />
        </SearchDialogHeader>
        <SearchDialogList />
      </SearchDialogContent>
    </SearchDialog>
  );
}
