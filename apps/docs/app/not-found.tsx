import { ArrowRight } from "lucide-react";
import type { Metadata } from "next";
import Link from "next/link";
import { HomeLayout } from "@/components/home-layout";
import { SiteFooter } from "@/components/site-footer";

const basePath = process.env.NEXT_PUBLIC_BASE_PATH ?? "";

export const metadata: Metadata = {
  title: "Page not found",
  description:
    "The requested Hyperliquid SDK documentation page does not exist. Open the documentation or use one of the site indexes.",
  robots: { index: false },
  alternates: { canonical: null },
  openGraph: null,
  twitter: null,
};

export default function NotFound() {
  return (
    <HomeLayout>
      <main id="main-content" className="not-found" tabIndex={-1}>
        <p className="eyebrow">
          <span /> 404 / PAGE NOT FOUND
        </p>
        <h1>That page is missing.</h1>
        <p>
          The page you requested does not exist on the Hyperliquid SDK documentation site. It may have moved, or the URL
          may be wrong.
        </p>
        <Link href="/docs/" className="hig-button" data-intent="primary">
          Open documentation <ArrowRight className="rtl-flip" size={16} aria-hidden="true" />
        </Link>
        <nav className="not-found-links" aria-label="Site indexes">
          <Link href="/">Home</Link>
          <Link href="/docs/">Documentation</Link>
          <a href={`${basePath}/llms.txt`}>llms.txt</a>
          <a href={`${basePath}/sitemap.xml`}>Sitemap</a>
        </nav>
      </main>
      <SiteFooter />
    </HomeLayout>
  );
}
