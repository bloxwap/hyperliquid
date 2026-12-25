import { createFromSource } from "fumadocs-core/search/server";
import { source } from "@/lib/source";

export const dynamic = "force-static";
export const { staticGET: GET } = createFromSource(source, {
  language: "english",
  // Client-side static search never calls sortBy; skipping the sort index shrinks search-index.json by ~220 KB.
  sort: { enabled: false },
});
