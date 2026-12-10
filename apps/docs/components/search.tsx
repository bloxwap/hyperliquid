"use client";

import { Alert, EmptyState, Skeleton } from "@bloxwap/hig/react/status";
import { useDocsSearch } from "fumadocs-core/search/client";
import { staticClient } from "fumadocs-core/search/client/orama-static";
import {
  SearchDialog,
  SearchDialogClose,
  SearchDialogContent,
  SearchDialogHeader,
  SearchDialogIcon,
  SearchDialogInput,
  SearchDialogList,
  SearchDialogOverlay,
  type SharedProps,
} from "fumadocs-ui/components/dialog/search";
import Link from "next/link";
import { type KeyboardEvent, useEffect, useRef } from "react";

const client = staticClient({ from: `${process.env.NEXT_PUBLIC_BASE_PATH ?? ""}/search-index.json` });

/** Where to go when a query matches nothing. */
const SUGGESTIONS = [
  { title: "Connect", href: "/docs/transports/" },
  { title: "Clients", href: "/docs/clients/" },
  { title: "Signing", href: "/docs/signing/" },
  { title: "Guides", href: "/docs/guides/" },
];

function allowNativeEnter(event: KeyboardEvent<HTMLElement>) {
  if (event.key === "Enter") event.stopPropagation();
}

/** HIG skeleton rows; only the first is announced, the others are decorative. */
function SearchSkeleton() {
  return (
    <div className="search-skeleton" aria-busy="true">
      <Skeleton label="Searching" />
      <div className="hig-skeleton" aria-hidden="true" />
      <div className="hig-skeleton" aria-hidden="true" />
    </div>
  );
}

function SearchEmpty({ onNavigate }: { onNavigate: () => void }) {
  return (
    <div className="search-empty" role="status">
      <EmptyState
        title="No matches"
        description="Try a method name, or start from a section:"
        action={
          <ul>
            {SUGGESTIONS.map((suggestion) => (
              <li key={suggestion.href}>
                <Link href={suggestion.href} onClick={onNavigate} onKeyDown={allowNativeEnter}>
                  {suggestion.title}
                </Link>
              </li>
            ))}
          </ul>
        }
      />
    </div>
  );
}

export default function DocsSearchDialog(props: SharedProps) {
  const { search, setSearch, query } = useDocsSearch({ client });
  const openerRef = useRef<HTMLElement | null>(null);
  const wasOpenRef = useRef(false);

  // Capture the trigger before Radix moves focus into the dialog so closing restores focus cleanly.
  if (props.open && !wasOpenRef.current && typeof document !== "undefined") {
    const active = document.activeElement;
    openerRef.current = active instanceof HTMLElement && active !== document.body ? active : null;
    wasOpenRef.current = true;
  } else if (!props.open && wasOpenRef.current) {
    wasOpenRef.current = false;
  }

  // The static index (~800 KB) is fetched and parsed on first use. Start that when the dialog
  // opens, so it is usually ready by the first keystroke instead of stalling the first query.
  useEffect(() => {
    if (props.open) Promise.resolve(client.search("")).catch(() => {});
  }, [props.open]);

  // `query.data` stays "empty" until the first query resolves, and Fumadocs hides the list for
  // `null` items, so a pending first query would otherwise render nothing at all.
  const pending = search.length > 0 && (query.isLoading || query.data === "empty");
  const items = query.data !== "empty" ? query.data : pending ? [] : null;

  const handleNavigate = () => {
    openerRef.current = null;
    props.onOpenChange(false);
  };

  return (
    <SearchDialog
      search={search}
      onSearchChange={setSearch}
      onSelect={() => {
        openerRef.current = null;
      }}
      isLoading={query.isLoading}
      error={query.error ?? undefined}
      {...props}
    >
      <SearchDialogOverlay className="search-overlay" />
      <SearchDialogContent
        className="search-dialog"
        onCloseAutoFocus={(event) => {
          const opener = openerRef.current;
          openerRef.current = null;
          if (opener?.isConnected) {
            event.preventDefault();
            opener.focus();
          }
        }}
      >
        <SearchDialogHeader className="search-header">
          <SearchDialogIcon />
          <SearchDialogInput aria-label="Search documentation" aria-busy={query.isLoading || undefined} />
          <SearchDialogClose onKeyDown={allowNativeEnter} />
        </SearchDialogHeader>
        <SearchDialogList
          className="search-list"
          items={query.error ? null : items}
          Empty={() => (pending ? <SearchSkeleton /> : <SearchEmpty onNavigate={handleNavigate} />)}
        />
        {query.error && (
          <div className="search-error">
            <Alert severity="error" title="Search unavailable" announce={false}>
              <p>Reload to retry, or use the navigation.</p>
            </Alert>
          </div>
        )}
      </SearchDialogContent>
    </SearchDialog>
  );
}
