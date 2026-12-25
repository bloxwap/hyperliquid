/**
 * Pagination support for time-ranged Info API endpoints.
 *
 * Time-ranged responses are capped server-side (see each `*All`/`*Pages` helper for its endpoint's
 * page size), and the documented way to read a larger range is to re-request with `startTime` set
 * to the last returned timestamp (`startTime` is inclusive). {@linkcode fetchPages} drives that
 * loop as an async generator: it re-requests the boundary timestamp and discards the records it
 * has already yielded, so a page capped in the middle of a same-millisecond cluster neither skips
 * the cluster's remainder nor duplicates the overlap. {@linkcode collectPages} buffers such a
 * stream into one array. {@linkcode collectPagesConcurrently} produces the same array from requests
 * that overlap on the wire.
 *
 * @module
 */

import * as v from "valibot";
import { parse } from "../../../../_base.ts";

/** Default for {@linkcode PaginationOptions.maxPages}. */
const DEFAULT_MAX_PAGES = 100;

/**
 * Options for the paginated `*All` and `*Pages` info helpers.
 * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/info-endpoint#pagination
 */
export const PaginationOptions = /* @__PURE__ */ (() => {
  return v.object({
    /**
     * Maximum number of pages to fetch before giving up (a finite positive integer).
     *
     * Safety bound against a misbehaving server: every page is a separate request, so an endpoint
     * that never returns a short page would otherwise be re-requested forever.
     * @default 100
     */
    maxPages: v.optional(v.pipe(v.number(), v.integer(), v.minValue(1)), DEFAULT_MAX_PAGES),
  });
})();
/** Options accepted by the paginated `*All` and `*Pages` Info API helpers. */
export type PaginationOptions = v.InferInput<typeof PaginationOptions>;

/**
 * Fetches a time-ranged endpoint page by page, yielding each page's new records in request order.
 *
 * The first request uses `startTime`; each full page is followed by a request whose `startTime`
 * is the page's newest timestamp — the maximum is taken, so the within-page order does not
 * matter. Because `startTime` is inclusive, the boundary millisecond is re-requested and the
 * records already yielded are dropped from the next page, matched by `keyOf` with multiset
 * semantics within the boundary cluster. This keeps a page capped mid-cluster correct: nothing
 * is skipped and nothing is duplicated, as long as `keyOf` identifies a record within a single
 * millisecond (see each helper for its endpoint's key).
 *
 * The generator ends when a page comes back empty or short (fewer than `pageLimit` elements), or
 * when it contributes nothing new and its newest timestamp does not pass the running watermark.
 * Such a page is dropped rather than yielded, so a server that ignores `startTime` and repeats a
 * page can neither cause duplicates nor an infinite loop.
 *
 * Nothing is requested until iteration starts: the generator is lazy, so breaking out of a
 * `for await` loop stops the walk without issuing further requests. Options are validated on the
 * first `next()` call, before the first request is made.
 *
 * @param fetchPage Issues one request for the given `startTime` and resolves with its page.
 * @param startTime Start time of the whole range (in ms since epoch).
 * @param pageLimit The endpoint's per-response cap; a page with fewer elements ends the range.
 * @param timeOf Reads an element's timestamp (in ms since epoch).
 * @param keyOf Reads an element's identity, unique within one millisecond (used to drop the
 *   inclusive-boundary overlap).
 * @param options Pagination options; validated before the first request is made.
 * @return An async generator yielding each fetched page's new records, without duplicates.
 *
 * @throws {ValidationError} When `options` fails validation (thrown by the first `next()` call,
 *   before any request is sent).
 */
export async function* fetchPages<T>(
  fetchPage: (startTime: number) => Promise<T[]>,
  startTime: number,
  pageLimit: number,
  timeOf: (item: T) => number,
  keyOf: (item: T) => string,
  options?: PaginationOptions,
): AsyncGenerator<T[], void, undefined> {
  const { maxPages } = parse(PaginationOptions, options ?? {});
  /** Newest timestamp yielded so far; `tail` holds the keys yielded at that millisecond. */
  let watermark = -Infinity;
  let tail = new Map<string, number>();
  let nextStartTime = startTime;
  for (let page = 0; page < maxPages; page++) {
    const items = await fetchPage(nextStartTime);
    if (items.length === 0) return; // range exhausted (or empty from the start)
    let pageMax = -Infinity;
    for (const item of items) {
      const time = timeOf(item);
      if (Number.isFinite(time) && time > pageMax) pageMax = time;
    }
    // The page has no finite timestamps or does not reach what is already yielded: a malformed page
    // or a repeat from a server ignoring `startTime`. Drop it and stop instead of looping until maxPages.
    if (!Number.isFinite(pageMax) || pageMax < watermark) return;
    const advancing = pageMax > watermark;
    const fresh: T[] = [];
    // Count overlap within this response without consuming the cumulative history. A later
    // full page can repeat only part of the boundary cluster, then repeat earlier records again.
    const boundaryOccurrences = new Map<string, number>();
    for (const item of items) {
      const time = timeOf(item);
      if (!Number.isFinite(time) || time < watermark) continue; // malformed or stale repeat
      if (time === watermark) {
        const key = keyOf(item);
        const occurrence = (boundaryOccurrences.get(key) ?? 0) + 1;
        boundaryOccurrences.set(key, occurrence);
        if (occurrence <= (tail.get(key) ?? 0)) continue; // inclusive-boundary overlap: already yielded
      }
      fresh.push(item);
    }
    if (!advancing && fresh.length === 0) return; // nothing new at the boundary: stop
    if (advancing) {
      watermark = pageMax;
      tail = new Map();
    }
    for (const item of fresh) {
      if (timeOf(item) === watermark) {
        const key = keyOf(item);
        tail.set(key, (tail.get(key) ?? 0) + 1);
      }
    }
    yield fresh;
    if (items.length < pageLimit) return; // short page: nothing more to fetch
    nextStartTime = watermark; // inclusive: re-requests the boundary, overlap dropped above
  }
}

/**
 * Collects every page of a `*Pages` async generator into one array, in iteration order.
 *
 * @param pages The page stream to drain (e.g. the result of a `*Pages` helper).
 * @return The concatenation of every yielded page.
 */
export async function collectPages<T>(pages: AsyncIterable<T[]>): Promise<T[]> {
  const all: T[] = [];
  for await (const page of pages) {
    for (let i = 0; i < page.length; i++) {
      all.push(page[i]);
    }
  }
  return all;
}

/** One slice of a time range, prefetched by {@linkcode collectPagesConcurrently}. */
interface PrefetchWindow<T> {
  /** First millisecond of the window (inclusive). */
  start: number;
  /** Last millisecond of the window (inclusive); `Infinity` when the range has no end. */
  end: number;
  /** Records received so far, oldest first. */
  items: T[];
  /** Whether `items` is everything the window holds, rather than a prefix of it. */
  complete: boolean;
}

/**
 * Splits `start..end` into at most `maxWindows` disjoint windows, each expected to hold one record
 * fewer than `pageLimit` at the median record spacing of `firstPage`.
 *
 * Windows are cut half a spacing away from the expected record times, so timestamps that jitter
 * by a few milliseconds do not push a window over the page limit. Only the part of the range up
 * to the local clock is split: the last window runs to `end`, so a wrong clock costs requests, not
 * records. When `maxWindows` is too small to reach `end`, the rest of the range is left out.
 */
function planWindows<T>(
  firstPage: T[],
  start: number,
  end: number,
  pageLimit: number,
  timeOf: (item: T) => number,
  maxWindows: number,
): PrefetchWindow<T>[] {
  const gaps: number[] = [];
  for (let i = 1; i < firstPage.length; i++) gaps.push(timeOf(firstPage[i]) - timeOf(firstPage[i - 1]));
  gaps.sort((a, b) => a - b);
  const spacing = gaps[gaps.length >> 1];
  const firstSpan = Math.floor((pageLimit - 1.5) * spacing);
  const step = Math.floor((pageLimit - 1) * spacing);
  // Bail out when spacing/start is unusable or windows would collapse/invert (e.g. pageLimit <= 1).
  if (!Number.isFinite(start) || !(spacing > 0) || !Number.isFinite(spacing) || !(firstSpan >= 0) || !(step >= 1))
    return [];

  const windows: PrefetchWindow<T>[] = [];
  const limit = Math.min(maxWindows, 10_000);
  const splitEnd = Math.min(end, Date.now());
  let windowStart = start;
  // The first window also holds the re-requested boundary record.
  let windowEnd = start + firstSpan;
  while (windows.length < limit) {
    const last = !(windowEnd < splitEnd);
    windows.push({ start: windowStart, end: last ? end : windowEnd, items: [], complete: false });
    if (last) break;
    windowStart = windowEnd + 1;
    windowEnd += step;
  }
  return windows;
}

/**
 * Collects a time-ranged endpoint into one array like {@linkcode fetchPages} piped through
 * {@linkcode collectPages}, with up to `concurrency` requests in flight.
 *
 * The first page is fetched alone and gives the record spacing. The rest of the range is split
 * into disjoint windows that should each fit one response; a window that comes back full is walked
 * further on its own, so a change in spacing loses nothing. An empty window stops the prefetch,
 * which keeps the requests wasted on a gap to about `concurrency`. The result is then assembled by
 * running {@linkcode fetchPages} over the prefetched records, requesting only what they do not
 * cover. Boundary deduplication, the `maxPages` truncation point and the stop conditions are
 * therefore those of the serial walk, not a second implementation of them.
 *
 * `maxPages` bounds the pages of that serial walk, and the prefetch separately to `maxPages - 1`
 * requests, so at most `2 * maxPages - 1` requests are sent.
 *
 * The first failed request rejects the call and aborts the requests still in flight.
 *
 * @param fetchPage Issues one request and resolves with its page, oldest record first. An
 *   `undefined` end time stands for the end of the whole range.
 * @param startTime Start time of the whole range (in ms since epoch).
 * @param endTime End time of the whole range (in ms since epoch), `Infinity` when it has none.
 * @param pageLimit The endpoint's per-response cap; a page with fewer elements ends the range.
 * @param timeOf Reads an element's timestamp (in ms since epoch).
 * @param keyOf Reads an element's identity, unique within one millisecond.
 * @param maxPages Page bound, see {@linkcode PaginationOptions.maxPages}.
 * @param concurrency Maximum number of requests in flight.
 * @param signal Signal of the caller, forwarded to every request.
 * @return The records the serial walk would return, in the same order.
 */
export async function collectPagesConcurrently<T>(
  fetchPage: (startTime: number, endTime: number | undefined, signal: AbortSignal | undefined) => Promise<T[]>,
  startTime: number,
  endTime: number,
  pageLimit: number,
  timeOf: (item: T) => number,
  keyOf: (item: T) => string,
  maxPages: number,
  concurrency: number,
  signal?: AbortSignal,
): Promise<T[]> {
  const firstPage = await fetchPage(startTime, undefined, signal);
  if (pageLimit < 1 || firstPage.length < pageLimit) return firstPage;

  const boundary = timeOf(firstPage[firstPage.length - 1]);
  const windows = planWindows(firstPage, boundary, endTime, pageLimit, timeOf, maxPages - 1);
  /** Prefetch requests left for walking full windows, once every window has its first request. */
  let spare = maxPages - 1 - windows.length;
  let nextWindow = 0;

  // Linked by hand: `AbortSignal.any` rejects signals from a polyfill or another realm.
  const controller = new AbortController();
  const onAbort = (): void => controller.abort(signal?.reason);
  if (signal?.aborted) onAbort();
  signal?.addEventListener("abort", onAbort, { once: true });

  const prefetch = async (): Promise<void> => {
    while (nextWindow < windows.length && !controller.signal.aborted) {
      const window = windows[nextWindow++];
      let received = 0;
      const pages = fetchPages(
        async (start) => {
          const page = await fetchPage(start, window.end === endTime ? undefined : window.end, controller.signal);
          // A no-op unless the server ignores the requested bounds.
          const inside = page.filter((item) => !(timeOf(item) < start || timeOf(item) > window.end));
          received = inside.length;
          return inside;
        },
        window.start,
        pageLimit,
        timeOf,
        keyOf,
        { maxPages },
      );
      for await (const page of pages) {
        for (const item of page) window.items.push(item);
        if (received < pageLimit) continue; // short page: the walk ends by itself
        if (spare === 0 || controller.signal.aborted) break;
        spare--;
      }
      window.complete = received < pageLimit;
      // A gap longer than a window, or the end of the history: the serial walk crosses either with
      // one request, so stop spending one per window on it.
      if (window.items.length === 0) nextWindow = windows.length;
    }
  };

  try {
    await Promise.all(Array.from({ length: Math.min(concurrency, windows.length) }, prefetch));
  } catch (error) {
    controller.abort(error);
    throw error;
  } finally {
    signal?.removeEventListener("abort", onAbort);
  }

  /** The page the server would return for `start`, or `undefined` when not all of it was prefetched. */
  const prefetchedPage = (start: number): T[] | undefined => {
    const page: T[] = [];
    for (const window of windows) {
      if (window.end < start) continue;
      for (const item of window.items) {
        if (timeOf(item) < start) continue;
        page.push(item);
        if (page.length === pageLimit) return page;
      }
      if (!window.complete) return undefined;
    }
    return windows.at(-1)?.end === endTime ? page : undefined;
  };

  let pending: T[] | undefined = firstPage;
  return collectPages(
    fetchPages(
      async (start) => {
        const page = pending ?? prefetchedPage(start) ?? (await fetchPage(start, undefined, signal));
        pending = undefined;
        return page;
      },
      startTime,
      pageLimit,
      timeOf,
      keyOf,
      { maxPages },
    ),
  );
}
