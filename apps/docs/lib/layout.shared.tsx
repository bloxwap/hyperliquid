import type { BaseLayoutProps } from "fumadocs-ui/layouts/shared";
import Image from "next/image";

const basePath = process.env.NEXT_PUBLIC_BASE_PATH ?? "";

export function baseOptions(): BaseLayoutProps {
  return {
    nav: {
      url: "/",
      title: (
        <span className="brand brand-lockup">
          <Image src={`${basePath}/logos/bloxwap-icon-green.svg`} alt="Bloxwap" width={28} height={28} priority />
          <span className="brand-product">Hyperliquid SDK</span>
        </span>
      ),
    },
    links: [
      { text: "Docs", url: "/docs/", active: "nested-url" },
      { text: "Bloxwap", url: "https://bloxwap.github.io/" },
    ],
    githubUrl: "https://github.com/bloxwap/hyperliquid",
    // Dark-only by brand decision; see components/provider.tsx.
    themeSwitch: { enabled: false },
  };
}
