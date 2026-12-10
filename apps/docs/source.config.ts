import { defineConfig, defineDocs } from "fumadocs-mdx/config";
import rehypeRaw from "rehype-raw";
import { remarkCallouts } from "./lib/remark-callouts";
import { remarkStripLeadingH1 } from "./lib/remark-strip-h1";

export const docs = defineDocs({
  dir: "./content/docs",
  docs: { files: ["**/*.md", "!SUMMARY.md"] },
});

export default defineConfig({
  mdxOptions: {
    // Strip leading H1 before remarkHeading/rehypeToc so `<DocsTitle>` owns the page title;
    // GitHub alerts render as HIG callouts (components/mdx.tsx).
    remarkPlugins: (plugins) => [remarkStripLeadingH1, remarkCallouts, ...plugins],
    // Preserve native Markdown HTML and Fumadocs' generated MDX exports together.
    rehypePlugins: [
      [
        rehypeRaw,
        {
          passThrough: ["mdxjsEsm", "mdxFlowExpression", "mdxJsxFlowElement", "mdxJsxTextElement", "mdxTextExpression"],
        },
      ],
    ],
  },
});
