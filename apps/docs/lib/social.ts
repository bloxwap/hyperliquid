import type { Metadata } from "next";

export const siteUrl = new URL("https://bloxwap.github.io/hyperliquid/");
export const siteName = "Bloxwap Hyperliquid SDK";
export const homeTitle = "Bloxwap Hyperliquid SDK — TypeScript & Rust SDKs for Hyperliquid";
export const socialImageSize = { width: 1200, height: 630 };
export const homeDescription =
  "Fast, typed Hyperliquid SDKs for TypeScript, JavaScript, and Rust. Connect, trade, and subscribe with Bloxwap.";

/** Explicit PNG paths work on GitHub Pages without an image service; the landing card is home.png. */
export function socialImagePath(pageUrl: string) {
  return `/og/${pageUrl.replace(/^\/+|\/+$/g, "") || "home"}.png`;
}

export function socialMetadata(pageUrl: string, title: string, description: string, imagePageUrl = pageUrl): Metadata {
  // Canonicals describe the published site even when previewing without a base path.
  const path = pageUrl.replace(/^\/+|\/+$/g, "");
  const canonical = new URL(path ? `${path}/` : "", siteUrl).href;
  const url = new URL(socialImagePath(imagePageUrl).slice(1), siteUrl).href;
  const alt = `${title} — ${siteName}`;

  return {
    description,
    // Point agents at the plain-text index of the whole site from every page.
    alternates: { canonical, types: { "text/plain": new URL("llms.txt", siteUrl).href } },
    openGraph: {
      type: "website",
      siteName,
      locale: "en_US",
      url: canonical,
      title,
      description,
      images: [{ url, ...socialImageSize, type: "image/png", alt }],
    },
    twitter: {
      card: "summary_large_image",
      site: "@bloxwap",
      title,
      description,
      images: [{ url, alt }],
    },
  };
}
