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

/** A pending timeout: one node of the {@linkcode TimeoutWheel}'s deadline-sorted queue. */
class TimeoutEntry {
  /**
   * Monotonic due time, `runtime.monotonicNow() + ms` stamped at schedule time. A delay beyond 2^31-1 ms is
   * clamped to 1 ms up front, mirroring the runtime's own clamp (Bun/Node fire such timers almost
   * immediately, with a `TimeoutOverflowWarning` the wheel does not reproduce): stamping the
   * CLAMPED deadline is what keeps a covered re-arm from re-clamping into a 1 ms spin.
   */
  deadline: number;
  /** Target aborted at the deadline; released immediately when cancelled or fired. */
  target: AbortableTarget | undefined;
  /**
   * Memoized abort reason, created lazily: a request that settles before its deadline never needs
   * it, and callers classify timeouts by reference (`error === timeout.reason`), so the abort and
   * every `reason` read must observe the same object.
   */
  private _reason: Error | undefined;
  /** Set by `cancel()`: the remaining tombstone is skipped or removed during compaction. */
  cancelled = false;
  /** Bound cancel callback owned by the scheduling wheel (allocated once per wheel, not per entry). */
  private readonly _onCancel: (entry: TimeoutEntry) => void;

  constructor(deadline: number, target: AbortableTarget, onCancel: (entry: TimeoutEntry) => void) {
    this.deadline = deadline;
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

/**
 * A shared request-timeout scheduler: one deadline-sorted queue with at most ONE armed native
 * timer, in place of a per-request `setTimeout`/`clearTimeout` pair on the HTTP transport's hot
 * path.
 *
 * Per-request semantics are preserved exactly: the abort fires no earlier than `runtime.monotonicNow() + ms`
 * stamped at schedule time (the callback re-checks the deadline, so an early wake-up only
 * re-arms), with the same lazily-created `TimeoutError` reason, and equal deadlines fire in
 * insertion order, the way same-delay native timers would. What changes is the amortization: a
 * request whose deadline is covered by the already-armed timer — the common case, one transport
 * running requests that share a timeout value — costs a queue insert and nothing else, and
 * cancelling any but the head entry clears its controller and marks a tombstone. Tombstones are
 * compacted when they dominate storage; a head cursor avoids moving every later entry on drain.
 * The armed timer is also left in place when the queue drains, so the next schedule usually rides it for free; the callback fires to find an
 * empty queue and disarms. That stale timer is `unref`'d where the platform supports it: while a
 * request is in flight its fetch holds the event loop anyway, and once every request has settled
 * the timer must not extend the process's life (the per-request timers it replaces were cleared
 * on settle).
 */
export class TimeoutWheel {
  /** Sorted active suffix, plus cleared prefix slots awaiting amortized compaction. */
  private readonly _entries: (TimeoutEntry | undefined)[];
  /** First unconsumed slot; entries before it are cleared so they retain no request state. */
  private _head = 0;
  /** Tombstones in the active suffix, excluding consumed prefix slots. */
  private _cancelled = 0;
  /** The single armed native timer, or `undefined` when nothing is armed. */
  private _timer: TimerHandle | undefined;
  /** The deadline {@linkcode _timer} is armed for; never later than the head entry's deadline. */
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
    const entry = new TimeoutEntry(
      this._runtime.monotonicNow() + (ms > MAX_TIMEOUT_DELAY_MS ? 1 : ms),
      target,
      this._cancelEntry,
    );
    // Sorted insert: inserting after existing equals keeps equal deadlines FIFO.
    const entries = this._entries;
    if (entries.length === 0 || entries[entries.length - 1]!.deadline <= entry.deadline) {
      entries.push(entry);
    } else {
      let lo = this._head;
      let hi = entries.length;
      while (lo < hi) {
        const mid = (lo + hi) >>> 1;
        if (entries[mid]!.deadline <= entry.deadline) lo = mid + 1;
        else hi = mid;
      }
      entries.splice(lo, 0, entry);
    }
    // Re-arm only when the entry out-ranks the armed timer; a timer armed for an earlier-or-equal
    // deadline covers it — the callback fires first and re-arms for what remains.
    if (this._timer === undefined || this._timerDeadline > entry.deadline) this._rearm();
    return entry;
  }

  /** Withdraws a live entry without retaining its controller until an earlier deadline. */
  private _cancel(entry: TimeoutEntry): void {
    if (entry.cancelled) return; // already cancelled or fired
    entry.cancelled = true;
    entry.target = undefined;
    // The usual HTTP path schedules one request and cancels it before the next: clear the
    // singleton directly, without tombstone accounting or a compaction pass.
    const entries = this._entries;
    if (this._head + 1 === entries.length && entries[this._head] === entry) {
      if (this._head === 0) entries.pop();
      else entries.length = 0;
      this._head = 0;
      return;
    }
    this._cancelled++;
    if (
      entries[this._head] === entry ||
      (this._cancelled >= 64 && this._cancelled * 2 >= entries.length - this._head)
    ) {
      this._trim();
    }
    // No re-arm: the timer's deadline is <= the old head's, hence <= the new head's — it still
    // covers the queue. And when the queue ran dry, the armed timer is left stale on purpose
    // (see the class doc): the next schedule then usually skips arming entirely.
  }

  /**
   * Discards the cancelled head and occasionally compacts storage. Each compaction removes at
   * least half the active suffix or consumed prefix, with a small floor to keep short bursts
   * cheap. Thus one stalled request retains at most 63 cancelled entries, not a traffic-sized
   * history; their controllers are already released even before this pass.
   */
  private _trim(): void {
    const entries = this._entries;
    while (entries[this._head]?.cancelled) {
      entries[this._head++] = undefined;
      this._cancelled--;
    }
    if (this._head === entries.length) {
      entries.length = 0;
      this._head = 0;
      return;
    }
    const active = entries.length - this._head;
    if (
      (this._head >= 64 && this._head * 2 >= entries.length) ||
      (this._cancelled >= 64 && this._cancelled * 2 >= active)
    ) {
      let write = 0;
      for (let read = this._head; read < entries.length; read++) {
        const entry = entries[read]!;
        if (!entry.cancelled) entries[write++] = entry;
      }
      entries.length = write;
      this._head = 0;
      this._cancelled = 0;
    }
  }

  /** Fires every overdue entry in deadline order and re-arms for what remains. */
  private _onTimer(): void {
    this._timer = undefined; // the timer that got us here has fired
    const now = this._runtime.monotonicNow();
    const entries = this._entries;
    for (;;) {
      this._trim();
      const head = entries[this._head];
      if (head === undefined || head.deadline > now) break;
      entries[this._head++] = undefined;
      const target = head.target!;
      head.target = undefined;
      head.cancelled = true;
      // Abort listeners may re-enter the wheel (schedule/cancel from signal handlers): the loop
      // re-reads the head each pass, and the trailing _rearm settles the timer state either way.
      // Trim before callbacks so a reentrant schedule sees an empty wheel after its final entry.
      this._trim();
      target.abort(head.reason);
    }
    this._rearm();
  }

  /** (Re)arms the native timer for the current head's deadline; disarms when the queue is empty. */
  private _rearm(): void {
    if (this._timer !== undefined) {
      this._runtime.clearTimeout(this._timer);
      this._timer = undefined;
    }
    const head = this._entries[this._head];
    if (head === undefined) return;
    this._timerDeadline = head.deadline;
    // Clamp: a head already past due yields a negative delay, which Node warns about (TimeoutNegativeWarning).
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
