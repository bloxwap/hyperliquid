import type { Metadata, Viewport } from "next";
import type { ReactNode } from "react";
import { Provider } from "@/components/provider";
import { mono, sans } from "@/lib/fonts";
import { homeDescription, homeTitle, siteName, siteUrl, socialMetadata } from "@/lib/social";
import "./global.css";

const basePath = process.env.NEXT_PUBLIC_BASE_PATH ?? "";

export const viewport: Viewport = {
  width: "device-width",
  initialScale: 1,
  viewportFit: "cover",
  themeColor: "#0a0a0a",
  colorScheme: "dark",
};

export const metadata: Metadata = {
  ...socialMetadata("/", homeTitle, homeDescription),
  metadataBase: siteUrl,
  icons: { icon: [{ url: `${basePath}/icon.svg`, type: "image/svg+xml" }] },
  title: { default: homeTitle, template: `%s · ${siteName}` },
};

export default function RootLayout({ children }: { children: ReactNode }) {
  return (
    <html
      lang="en"
      dir="ltr"
      className={`${sans.variable} ${mono.variable} dark`}
      style={{ colorScheme: "dark" }}
      suppressHydrationWarning
    >
      <body className="flex min-h-screen flex-col antialiased">
        <a className="skip-link" href="#main-content">
          Skip to main content
        </a>
        <Provider>{children}</Provider>
      </body>
    </html>
  );
}
