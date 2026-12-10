"use client";

import { HIGProvider } from "@bloxwap/hig/react/provider";
import { RootProvider } from "fumadocs-ui/provider/next";
import { lazy, type ReactNode } from "react";

const SearchDialog = lazy(() => import("./search"));

/**
 * Fumadocs handles routing and search in dark-only mode (no theme switcher or 'd' hotkey); HIGProvider supplies
 * comfortable density and follows the OS reduced-motion setting without a feedback sink.
 */
export function Provider({ children }: { children: ReactNode }) {
  return (
    <RootProvider theme={{ enabled: false }} search={{ SearchDialog, preload: false }}>
      <HIGProvider density="comfortable" locale="en">
        {children}
      </HIGProvider>
    </RootProvider>
  );
}
