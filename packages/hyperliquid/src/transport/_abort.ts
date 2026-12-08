/**
 * AbortSignal wiring helpers shared by the transports.
 * @module
 */

import { DOMException_, Promise_ } from "./_polyfills.ts";
import { resolveRuntime, type Runtime, type TimerHandle } from "./runtime.ts";

/** Shared detach function for relays that need no cleanup. */
function noop(): void {
  // Intentionally empty; a statement keeps coverage tooling from treating the call as unhit.
  return;
}

/** Longest delay `setTimeout` accepts without clamping to ~1 ms: 2^31-1, the same bound the rate limiter slices at. */
const MAX_TIMEOUT_DELAY_MS = 2_147_483_647;

/** Lazily-created reason behind {@linkcode DISABLED_TIMEOUT}; memoized so reference classification holds. */
let disabledReason: Error | undefined;

/**
 * The handle every disabled timeout shares: no queue entry and no timer exist for it, so one
 * frozen object serves all callers instead of a fresh allocation per schedule. `reason` stays
 * lazy and memoized like a live handle's — callers classify timeouts by reference — and
 * `cancel` is a no-op.
 */
const DISABLED_TIMEOUT: { reason: Error; cancel: () => void } = Object.freeze({
  get reason(): Error {
    return (disabledReason ??= new DOMException_("Signal timed out.", "TimeoutError"));
  },
  cancel: noop,
});

/** Target that a {@linkcode TimeoutWheel} or abort relay can abort. */
export interface AbortableTarget {
  /** Aborts the target with an optional reason. */
  abort(reason?: unknown): void;
}

/** A pending timeout: one node of the {@linkcode TimeoutWheel}'s indexed binary min-heap. */
class TimeoutEntry {
  /**
   * Monotonic due time, `runtime.monotonicNow() + ms` stamped at schedule time. A delay beyond 2^31-1 ms is
   * clamped to 1 ms up front, mirroring the runtime's own clamp (Bun/Node fire such timers almost
   * immediately, with a `TimeoutOverflowWarning` the wheel does not reproduce): stamping the
   * CLAMPED deadline is what keeps a covered re-arm from re-clamping into a 1 ms spin.
   */
  deadline: number;
  /** Insertion order tie-breaker so equal deadlines fire strictly FIFO. */
  readonly seq: number;
  /** Current position in the heap array, or `-1` once cancelled or fired. */
  index: number;
  /** Target aborted at the deadline; released immediately when cancelled or fired. */
  target: AbortableTarget | undefined;
  /**
   * Memoized abort reason, created lazily: a request that settles before its deadline never needs
   * it, and callers classify timeouts by reference (`error === timeout.reason`), so the abort and
   * every `reason` read must observe the same object.
   */
  private _reason: Error | undefined;
  /** Bound cancel callback owned by the scheduling wheel (allocated once per wheel, not per entry). */
  private readonly _onCancel: (entry: TimeoutEntry) => void;

  constructor(
    deadline: number,
    seq: number,
    index: number,
    target: AbortableTarget,
    onCancel: (entry: TimeoutEntry) => void,
  ) {
    this.deadline = deadline;
    this.seq = seq;
    this.index = index;
    this.target = target;
    this._onCancel = onCancel;
  }

  /** Lazily-created, memoized `TimeoutError` reason for reference classification. */
  get reason(): Error {
    return (this._reason ??= new DOMException_("Signal timed out.", "TimeoutError"));
  }

  /** Withdraws this timeout entry from its wheel. */
  cancel(): void {
    this._onCancel(this);
  }
}

/** True when `a` must fire before `b` (earlier deadline, or earlier insertion at equal deadline). */
function before(a: TimeoutEntry, b: TimeoutEntry): boolean {
  return a.deadline < b.deadline || (a.deadline === b.deadline && a.seq < b.seq);
}

/**
 * A shared request-timeout scheduler: one indexed binary min-heap with at most ONE armed native
 * timer, in place of a per-request `setTimeout`/`clearTimeout` pair on the transport hot paths.
 *
 * Per-request semantics are preserved exactly: the abort fires no earlier than `runtime.monotonicNow() + ms`
 * stamped at schedule time (the callback re-checks the deadline, so an early wake-up only
 * re-arms), with the same lazily-created `TimeoutError` reason, and equal deadlines fire in
 * insertion order, the way same-delay native timers would.
 *
 * Using an indexed min-heap keeps monotonic schedules O(1) (append with one parent check),
 * mixed out-of-order deadlines O(log n) (avoiding O(n) array `splice` shifts), and cancellations
 * O(log n) with zero tombstones and zero retained entries behind stalled requests.
 * The armed timer is left in place when the heap drains, so the next schedule usually rides it for
 * free; that stale timer is `unref`'d where the platform supports it.
 */
export class TimeoutWheel {
  /** Binary min-heap of live entries ordered by `(deadline, seq)`. */
  private readonly _entries: TimeoutEntry[];
  /** Monotonic tie-breaker assigned at schedule time. */
  private _nextSeq = 0;
  /** The single armed native timer, or `undefined` when nothing is armed. */
  private _timer: TimerHandle | undefined;
  /** The deadline {@linkcode _timer} is armed for; never later than the root entry's deadline. */
  private _timerDeadline: number;
  /** Clock and scheduler, resolved once at construction; deadlines read its monotonic time. */
  private readonly _runtime: Runtime;
  /** Shared cancel callback handed to every entry, avoiding a closure allocation per schedule. */
  private readonly _cancelEntry: (entry: TimeoutEntry) => void;

  constructor(runtime?: Partial<Runtime>) {
    this._runtime = resolveRuntime(runtime);
    this._entries = [];
    this._timer = undefined;
    this._timerDeadline = 0;
    this._cancelEntry = (entry: TimeoutEntry): void => this._cancel(entry);
  }

  /**
   * Arms a timeout for `target`, returning a handle whose `reason` is the lazily-created, memoized `TimeoutError` the abort fires with, and `cancel`
   * withdraws the entry (clear-on-settle).
   *
   * `null` — and any non-finite value — disables the timeout: no queue entry, no timer, just
   * the shared frozen DISABLED_TIMEOUT handle.
   */
  schedule(target: AbortableTarget, ms: number | null): { readonly reason: Error; cancel(): void } {
    if (ms === null || !Number.isFinite(ms)) return DISABLED_TIMEOUT;
    const entries = this._entries;
    const entry = new TimeoutEntry(
      this._runtime.monotonicNow() + (ms > MAX_TIMEOUT_DELAY_MS ? 1 : ms),
      ++this._nextSeq,
      entries.length,
      target,
      this._cancelEntry,
    );
    entries.push(entry);
    if (entries.length > 1) this._siftUp(entries.length - 1);
    // Re-arm only when the entry out-ranks the armed timer; a timer armed for an earlier-or-equal
    // deadline covers it — the callback fires first and re-arms for what remains.
    if (this._timer === undefined || this._timerDeadline > entry.deadline) this._rearm();
    return entry;
  }

  /** Withdraws a live entry immediately in O(log n) without leaving tombstones behind. */
  private _cancel(entry: TimeoutEntry): void {
    const index = entry.index;
    if (index === -1) return; // already cancelled or fired
    entry.index = -1;
    entry.target = undefined;
    const entries = this._entries;
    const last = entries.pop()!;
    if (index < entries.length) {
      entries[index] = last;
      last.index = index;
      if (index > 0 && before(last, entries[(index - 1) >>> 1]!)) this._siftUp(index);
      else this._siftDown(index);
    }
    // No re-arm: the timer's deadline is <= the old root's, hence <= the new root's — it still
    // covers the heap. And when the heap ran dry, the armed timer is left stale on purpose
    // (see the class doc): the next schedule then usually skips arming entirely.
  }

  /** Moves `entries[i]` up until the min-heap invariant holds. */
  private _siftUp(i: number): void {
    const entries = this._entries;
    const item = entries[i]!;
    while (i > 0) {
      const parentIdx = (i - 1) >>> 1;
      const parent = entries[parentIdx]!;
      if (!before(item, parent)) break;
      entries[i] = parent;
      parent.index = i;
      i = parentIdx;
    }
    entries[i] = item;
    item.index = i;
  }

  /** Moves `entries[i]` down until the min-heap invariant holds. */
  private _siftDown(i: number): void {
    const entries = this._entries;
    const len = entries.length;
    const item = entries[i]!;
    for (;;) {
      const left = (i << 1) + 1;
      if (left >= len) break;
      const right = left + 1;
      const smallest = right < len && before(entries[right]!, entries[left]!) ? right : left;
      const child = entries[smallest]!;
      if (!before(child, item)) break;
      entries[i] = child;
      child.index = i;
      i = smallest;
    }
    entries[i] = item;
    item.index = i;
  }

  /** Fires every overdue entry in deadline order and re-arms for what remains. */
  private _onTimer(): void {
    this._timer = undefined; // the timer that got us here has fired
    const now = this._runtime.monotonicNow();
    const entries = this._entries;
    while (entries.length > 0 && entries[0]!.deadline <= now) {
      const head = entries[0]!;
      head.index = -1;
      const last = entries.pop()!;
      if (entries.length > 0) {
        entries[0] = last;
        last.index = 0;
        this._siftDown(0);
      }
      const target = head.target!;
      head.target = undefined;
      // Abort listeners may re-enter the wheel (schedule/cancel from signal handlers): the heap
      // is already updated before user callbacks run, and `_rearm()` settles the timer afterward.
      target.abort(head.reason);
    }
    this._rearm();
  }

  /** (Re)arms the native timer for the current root's deadline; disarms when the heap is empty. */
  private _rearm(): void {
    if (this._timer !== undefined) {
      this._runtime.clearTimeout(this._timer);
      this._timer = undefined;
    }
    const head = this._entries[0];
    if (head === undefined) return;
    this._timerDeadline = head.deadline;
    // Clamp: a root already past due yields a negative delay, which Node warns about (TimeoutNegativeWarning).
    this._timer = this._runtime.setTimeout(
      () => this._onTimer(),
      Math.max(0, head.deadline - this._runtime.monotonicNow()),
    );
    // `unref` where the platform exposes it (Bun/Node timer objects); browser and fake timers
    // return a plain number, hence the guarded call — typed through `unknown` because the DOM
    // lib the TypeScript 7 gate compiles against types `setTimeout` as returning `number`.
    (this._timer as unknown as { unref?: () => void }).unref?.();
  }
}

/** Resolves or rejects with `promise`, or rejects with `signal.reason` once `signal` aborts, whichever comes first. */
export function race<T>(promise: Promise<T>, signal: AbortSignal | undefined): Promise<T> {
  if (!signal) return promise;
  if (signal.aborted) return Promise.reject(signal.reason);
  const aborted = Promise_.withResolvers<never>();
  const onAbort = (): void => aborted.reject(signal.reason);
  signal.addEventListener("abort", onAbort, { once: true });
  return Promise.race([promise, aborted.promise]).finally(() => signal.removeEventListener("abort", onAbort));
}

/** Relays abort events from up to two signals into `target` without allocating a sources array. */
export function relay2(
  a: AbortSignal | null | undefined,
  b: AbortSignal | null | undefined,
  target: AbortableTarget,
): () => void {
  if (!a) {
    if (!b) return noop;
    if (b.aborted) {
      target.abort(b.reason);
      return noop;
    }
    const onB = (): void => target.abort(b.reason);
    b.addEventListener("abort", onB, { once: true });
    return () => b.removeEventListener("abort", onB);
  }
  if (!b) {
    if (a.aborted) {
      target.abort(a.reason);
      return noop;
    }
    const onA = (): void => target.abort(a.reason);
    a.addEventListener("abort", onA, { once: true });
    return () => a.removeEventListener("abort", onA);
  }
  if (a.aborted) {
    target.abort(a.reason);
    return noop;
  }
  if (b.aborted) {
    target.abort(b.reason);
    return noop;
  }
  const onA = (): void => target.abort(a.reason);
  const onB = (): void => target.abort(b.reason);
  a.addEventListener("abort", onA, { once: true });
  b.addEventListener("abort", onB, { once: true });
  return () => {
    a.removeEventListener("abort", onA);
    b.removeEventListener("abort", onB);
  };
}

/** Relays abort events from `sources` into `target` and returns a detach function. */
export function relay(sources: (AbortSignal | null | undefined)[], target: AbortableTarget): () => void {
  // Fast paths avoid allocating the detach controller: no sources means nothing to
  // relay, and a single source can be detached with `removeEventListener` instead.
  let single: AbortSignal | undefined;
  let multiple = false;
  for (const source of sources) {
    if (!source) continue;
    if (single) {
      multiple = true;
      break;
    }
    single = source;
  }

  if (!single) return noop;

  if (!multiple) {
    const source = single;
    if (source.aborted) {
      target.abort(source.reason);
      return noop;
    }
    const onAbort = (): void => target.abort(source.reason);
    source.addEventListener("abort", onAbort, { once: true });
    return () => source.removeEventListener("abort", onAbort);
  }

  // Multiple sources: one listener per source, added with plain `once: true` and removed by a
  // detach loop. The `{ signal }` registration form (a relay controller aborted on detach) costs
  // ~1 µs more per listener in Bun than the manual pair.
  const attached: [AbortSignal, () => void][] = [];
  for (const source of sources) {
    if (!source) continue;
    if (source.aborted) {
      target.abort(source.reason);
      break;
    }
    const onAbort = (): void => target.abort(source.reason);
    source.addEventListener("abort", onAbort, { once: true });
    attached.push([source, onAbort]);
  }
  return () => {
    // A listener that already fired was removed by `once`; removing it again is a no-op.
    for (const [source, onAbort] of attached) source.removeEventListener("abort", onAbort);
  };
}
