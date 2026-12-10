import { DocsBody, DocsDescription, DocsPage, DocsTitle, EditOnGitHub } from "fumadocs-ui/layouts/docs/page";
import { createRelativeLink } from "fumadocs-ui/mdx";
import { ArrowUpRight } from "lucide-react";
import type { Metadata } from "next";
import { notFound } from "next/navigation";
import { SiteFooter } from "@/components/site-footer";
import { homeDescription, siteName, socialMetadata } from "@/lib/social";
import { source } from "@/lib/source";
import { getMDXComponents } from "@/mdx-components";

type PageProps = { params: Promise<{ slug?: string[] }> };

function markdownHref(href: string | undefined): string | undefined {
  if (!href || /^(?:[a-z][a-z\d+.-]*:|\/|#)/i.test(href) || !/\.md(?:#|$)/.test(href)) return href;
  // Fumadocs resolves file links with ./ or ../; GitHub also accepts bare filenames.
  const path = href.replace(/(^|\/)README\.md(?=#|$)/, "$1index.md");
  return path.startsWith(".") ? path : `./${path}`;
}

export default async function Page({ params }: PageProps) {
  const page = source.getPage((await params).slug);
  if (!page) notFound();
  const MDX = page.data.body;
  const RelativeLink = createRelativeLink(source, page);
  const originalPath = page.path.replace(/(^|\/)index\.md$/, "$1README.md");

  return (
    <DocsPage toc={page.data.toc} full={page.data.full} footer={{ className: "page-nav", children: <SiteFooter /> }}>
      <DocsTitle id="main-content" tabIndex={-1}>
        {page.data.title}
      </DocsTitle>
      <DocsDescription>{page.data.description}</DocsDescription>
      <DocsBody>
        <MDX
          components={getMDXComponents({
            a: ({ href, ...props }) => <RelativeLink {...props} href={markdownHref(href)} />,
          })}
        />
      </DocsBody>
      <EditOnGitHub
        className="edit-on-github edit-link"
        href={`https://github.com/bloxwap/hyperliquid/edit/main/apps/docs/content/docs/${originalPath}`}
        target="_blank"
        rel="noopener noreferrer"
      >
        Edit this page on GitHub <ArrowUpRight className="rtl-flip" size={14} aria-hidden="true" />
      </EditOnGitHub>
    </DocsPage>
  );
}

export function generateStaticParams() {
  return source.generateParams();
}

export async function generateMetadata({ params }: PageProps): Promise<Metadata> {
  const page = source.getPage((await params).slug);
  if (!page) notFound();
  return {
    ...socialMetadata(page.url, `${page.data.title} · ${siteName}`, page.data.description ?? homeDescription),
    title: page.data.title,
  };
}
