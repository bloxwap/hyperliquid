import { DocsLayout } from "fumadocs-ui/layouts/docs";
import { ArrowUpRight } from "lucide-react";
import type { ReactNode } from "react";
import { baseOptions } from "@/lib/layout.shared";
import { source } from "@/lib/source";

const basePath = process.env.NEXT_PUBLIC_BASE_PATH ?? "";

export default function Layout({ children }: { children: ReactNode }) {
  const { links: _links, ...options } = baseOptions();
  return (
    <DocsLayout
      tree={source.getPageTree()}
      {...options}
      sidebar={{
        defaultOpenLevel: 1,
        footer: (
          <div className="docs-sidebar-footer">
            <a href="https://bloxwap.app" className="docs-app-link" target="_blank" rel="noopener noreferrer">
              Open Bloxwap <ArrowUpRight className="rtl-flip" size={16} aria-hidden="true" />
            </a>
            <div className="docs-sidebar-links">
              <a href="https://bloxwap.github.io/">Bloxwap</a>
              <a href="https://bloxwap.github.io/privacy/">Privacy</a>
              <a href={`${basePath}/llms.txt`}>llms.txt</a>
            </div>
          </div>
        ),
      }}
    >
      {children}
    </DocsLayout>
  );
}
