import { defineDocs } from 'fumadocs-mdx/macro';
import { loader } from 'fumadocs-core/source';

const zhDocs = defineDocs({
  dir: 'content/docs/zh',
  docs: {
    async: false,
  },
});

const enDocs = defineDocs({
  dir: 'content/docs/en',
  docs: {
    async: false,
  },
});

export const zhSource = loader({
  baseUrl: '/docs',
  source: zhDocs.toFumadocsSource(),
});

export const enSource = loader({
  baseUrl: '/docs/en',
  source: enDocs.toFumadocsSource(),
});
