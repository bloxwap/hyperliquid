"use client";

import { useSearchContext } from "fumadocs-ui/contexts/search";
import { ChevronDown, Search } from "lucide-react";
import Image from "next/image";
import Link from "next/link";
import { usePathname } from "next/navigation";
import { type ReactNode, useEffect, useRef, useState } from "react";

const basePath = process.env.NEXT_PUBLIC_BASE_PATH ?? "";
const GITHUB_URL = "https://github.com/bloxwap/hyperliquid";
const NAV_LINK_CLASS =
  "inline-flex items-center gap-1 p-2 text-sm text-fd-muted-foreground transition-colors hover:text-fd-accent-foreground data-[active=true]:text-fd-primary";
const ICON_BUTTON_CLASS =
  "inline-flex items-center justify-center rounded-md p-1.5 text-sm font-medium transition-colors duration-100 hover:bg-fd-accent hover:text-fd-accent-foreground";

function GitHubIcon() {
  return (
    <svg aria-hidden="true" viewBox="0 0 24 24" fill="currentColor">
      <path d="M12 .297c-6.63 0-12 5.373-12 12 0 5.303 3.438 9.8 8.205 11.385.6.113.82-.258.82-.577 0-.285-.01-1.04-.015-2.04-3.338.724-4.042-1.61-4.042-1.61C4.422 18.07 3.633 17.7 3.633 17.7c-1.087-.744.084-.729.084-.729 1.205.084 1.838 1.236 1.838 1.236 1.07 1.835 2.809 1.305 3.495.998.108-.776.417-1.305.76-1.605-2.665-.3-5.466-1.332-5.466-5.93 0-1.31.465-2.38 1.235-3.22-.135-.303-.54-1.523.105-3.176 0 0 1.005-.322 3.3 1.23.96-.267 1.98-.399 3-.405 1.02.006 2.04.138 3 .405 2.28-1.552 3.285-1.23 3.285-1.23.645 1.653.24 2.873.12 3.176.765.84 1.23 1.91 1.23 3.22 0 4.61-2.805 5.625-5.475 5.92.42.36.81 1.096.81 2.22 0 1.606-.015 2.896-.015 3.286 0 .315.21.69.825.57C20.565 22.092 24 17.592 24 12.297c0-6.627-5.373-12-12-12" />
    </svg>
  );
}

/**
 * Lightweight native header for landing, trust, and 404 pages.
 *
 * Avoids pulling `fumadocs-ui/layouts/home` (Radix NavigationMenu + DismissableLayer + Floating UI)
 * onto non-docs pages while keeping the `#nd-nav`, `#nd-home-layout`, and `[data-search-full]` CSS hooks.
 */
export function HomeLayout({ children, className }: { children: ReactNode; className?: string }) {
  const { enabled, hotKey, setOpenSearch } = useSearchContext();
  const pathname = usePathname();
  const [openPath, setOpenPath] = useState<string | null>(null);
  const headerRef = useRef<HTMLElement>(null);
  const menuOpen = openPath === pathname;
  const closeMenu = () => setOpenPath(null);
  const toggleMenu = () => setOpenPath((current) => (current === pathname ? null : pathname));
  const docsActive = pathname === "/docs" || pathname.startsWith("/docs/");

  useEffect(() => {
    if (!menuOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpenPath(null);
    };
    const onPointerDown = (event: PointerEvent) => {
      if (headerRef.current && !headerRef.current.contains(event.target as Node)) {
        setOpenPath(null);
      }
    };
    document.addEventListener("keydown", onKeyDown);
    document.addEventListener("pointerdown", onPointerDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("pointerdown", onPointerDown);
    };
  }, [menuOpen]);

  return (
    <div
      id="nd-home-layout"
      className={["flex flex-1 flex-col min-h-dvh [--fd-layout-width:1400px]", className].filter(Boolean).join(" ")}
    >
      <header id="nd-nav" ref={headerRef} className="sticky h-14 top-0 z-40">
        <div
          className={[
            "backdrop-blur-lg border-b transition-colors *:mx-auto *:max-w-(--fd-layout-width) bg-fd-background/80",
            menuOpen ? "max-lg:shadow-lg max-lg:rounded-b-2xl" : "",
          ]
            .filter(Boolean)
            .join(" ")}
        >
          <nav className="flex h-14 w-full items-center px-4">
            <Link href="/" className="inline-flex min-w-0 items-center gap-2.5 font-semibold" onClick={closeMenu}>
              <span className="brand brand-lockup">
                <Image src={`${basePath}/logos/bloxwap-icon-green.svg`} alt="Bloxwap" width={28} height={28} priority />
                <span className="brand-product">Hyperliquid SDK</span>
              </span>
            </Link>

            <ul className="flex flex-row items-center gap-2 px-6 max-sm:hidden">
              <li>
                <Link href="/docs/" data-active={docsActive ? "true" : undefined} className={NAV_LINK_CLASS}>
                  Docs
                </Link>
              </li>
              <li>
                <a href="https://bloxwap.github.io/" className={NAV_LINK_CLASS}>
                  Bloxwap
                </a>
              </li>
            </ul>

            <div className="flex flex-row items-center justify-end gap-1.5 flex-1 max-lg:hidden">
              {enabled && (
                <button
                  type="button"
                  data-search-full=""
                  className="inline-flex items-center gap-2 rounded-full border bg-fd-secondary/50 p-1.5 ps-2.5 text-sm text-fd-muted-foreground transition-colors hover:bg-fd-accent hover:text-fd-accent-foreground w-full max-w-[240px]"
                  onClick={() => setOpenSearch(true)}
                >
                  <Search className="size-4" aria-hidden="true" />
                  Search
                  <div className="ms-auto inline-flex gap-0.5">
                    {hotKey.map((k) => (
                      <kbd key={String(k.key)} className="rounded-md border bg-fd-background px-1.5">
                        {k.display}
                      </kbd>
                    ))}
                  </div>
                </button>
              )}
              <a
                href={GITHUB_URL}
                rel="noreferrer noopener"
                target="_blank"
                aria-label="GitHub"
                className={`${ICON_BUTTON_CLASS} [&_svg]:size-4`}
              >
                <GitHubIcon />
              </a>
            </div>

            <div className="flex shrink-0 flex-row items-center ms-auto -me-1.5 lg:hidden">
              {enabled && (
                <button
                  type="button"
                  data-search=""
                  aria-label="Open Search"
                  className={`${ICON_BUTTON_CLASS} p-2 [&_svg]:size-4.5`}
                  onClick={() => setOpenSearch(true)}
                >
                  <Search aria-hidden="true" />
                </button>
              )}
              <button
                type="button"
                aria-label="Toggle Menu"
                aria-expanded={menuOpen}
                aria-controls="nd-nav-mobile-menu"
                className={`${ICON_BUTTON_CLASS} [&_svg]:size-5.5`}
                onClick={toggleMenu}
              >
                <ChevronDown
                  aria-hidden="true"
                  className={`transition-transform duration-300 ${menuOpen ? "rotate-180" : ""}`}
                />
              </button>
            </div>
          </nav>

          {menuOpen && (
            <div
              id="nd-nav-mobile-menu"
              className="flex flex-col p-4 sm:flex-row sm:items-center sm:justify-end lg:hidden"
            >
              <Link
                href="/docs/"
                data-active={docsActive ? "true" : undefined}
                className="inline-flex items-center gap-2 py-1.5 transition-colors hover:text-fd-popover-foreground/50 data-[active=true]:font-medium data-[active=true]:text-fd-primary sm:hidden"
                onClick={closeMenu}
              >
                Docs
              </Link>
              <a
                href="https://bloxwap.github.io/"
                className="inline-flex items-center gap-2 py-1.5 transition-colors hover:text-fd-popover-foreground/50 sm:hidden"
                onClick={closeMenu}
              >
                Bloxwap
              </a>
              <div className="-ms-1.5 flex flex-row items-center gap-2 max-sm:mt-2">
                <a
                  href={GITHUB_URL}
                  rel="noreferrer noopener"
                  target="_blank"
                  aria-label="GitHub"
                  className={`${ICON_BUTTON_CLASS} [&_svg]:size-4`}
                  onClick={closeMenu}
                >
                  <GitHubIcon />
                </a>
              </div>
            </div>
          )}
        </div>
      </header>
      {children}
    </div>
  );
}
