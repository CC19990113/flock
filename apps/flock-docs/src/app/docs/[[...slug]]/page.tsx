import { zhSource, enSource } from '@/lib/source';
import { DocsPage, DocsBody, DocsDescription, DocsTitle } from 'fumadocs-ui/layouts/notebook/page';
import { notFound } from 'next/navigation';
import defaultMdxComponents from 'fumadocs-ui/mdx';
import type { ComponentProps, ComponentType } from 'react';
import { CopyPageBtn } from '@/components/CopyPageBtn';
import { withBase } from '@/lib/data';
import {
  Card,
  CardGrid,
  LinkCard,
  Aside,
  Badge,
  Steps,
  Tabs,
  TabItem,
  HarnessMatrix,
  ToolBadge,
} from '@/components/DocPrimitives';

const DefaultLink = defaultMdxComponents.a as ComponentType<ComponentProps<'a'>>;

function MdxLink({ href, ...props }: ComponentProps<'a'>) {
  if (typeof href === 'string' && /^\/llms(-full)?\.txt$/.test(href)) {
    return <a href={withBase(href)} {...props} />;
  }
  return <DefaultLink href={href} {...props} />;
}

const mdxComponents = {
  ...defaultMdxComponents,
  a: MdxLink,
  Card,
  CardGrid,
  LinkCard,
  Aside,
  Badge,
  Steps,
  Tabs,
  TabItem,
  HarnessMatrix,
  ToolBadge,
};

export default async function Page(props: { params: Promise<{ slug?: string[] }> }) {
  const params = await props.params;
  const slug = params.slug ?? [];
  const isEn = slug[0] === 'en';
  const page = isEn ? enSource.getPage(slug.slice(1)) : zhSource.getPage(slug);
  if (!page) notFound();

  const MDX = page.data.body;

  return (
    <DocsPage toc={page.data.toc}>
      <DocsTitle>{page.data.title}</DocsTitle>
      <DocsDescription>{page.data.description}</DocsDescription>
      <CopyPageBtn title={page.data.title} isEn={isEn} />
      <DocsBody>
        <MDX components={mdxComponents} />
      </DocsBody>
    </DocsPage>
  );
}

export async function generateStaticParams() {
  const zhParams = zhSource.generateParams().map((p) => ({ slug: p.slug ?? [] }));
  const enParams = enSource.generateParams().map((p) => ({ slug: ['en', ...(p.slug ?? [])] }));
  return [...zhParams, ...enParams];
}

export async function generateMetadata(props: { params: Promise<{ slug?: string[] }> }) {
  const params = await props.params;
  const slug = params.slug ?? [];
  const isEn = slug[0] === 'en';
  const page = isEn ? enSource.getPage(slug.slice(1)) : zhSource.getPage(slug);
  if (!page) return {};
  return { title: `${page.data.title} · Flock`, description: page.data.description };
}
