/**
 * Tests for the abort wiring helpers: the multi-source relay's manual listener bookkeeping
 * (listeners are added with `once: true` and removed by a detach loop, an already-aborted
 * source fires immediately, and spent/null sources are skipped) and the {@linkcode TimeoutWheel}
 * shared timeout scheduler (deadline ordering, clear-on-settle, the single armed native timer).
 * @module
 */

import { beforeEach, describe, test } from "bun:test";
import { assert, assertEquals, assertIsError, assertStrictEquals } from "@jsr/std__assert";
import { FakeRuntime } from "../_fakeRuntime.ts";
import { relay, TimeoutWheel } from "../../src/transport/_abort.ts";

/** A live AbortController's signal, aborted with `reason` when given. */
function source(reason?: Error): AbortSignal {
  const controller = new AbortController();
  if (reason !== undefined) controller.abort(reason);
  return controller.signal;
}

describe("abort.relay", () => {
  describe("no sources", () => {
    test("returns a noop detach", () => {
      const target = new AbortController();
      const detach = relay([], target);
      detach();
      assert(!target.signal.aborted);
    });

    test("null and undefined entries alone count as no sources", () => {
      const target = new AbortController();
      const detach = relay([null, undefined], target);
      detach();
      assert(!target.signal.aborted);
    });
  });

  describe("single source", () => {
    test("relays the abort with the source's reason", () => {
      const target = new AbortController();
      const controller = new AbortController();
      relay([controller.signal], target);

      const reason = new Error("boom");
      controller.abort(reason);
      assert(target.signal.aborted);
      assertStrictEquals(target.signal.reason, reason);
    });

    test("detach stops the relay", () => {
      const target = new AbortController();
      const controller = new AbortController();
      const detach = relay([controller.signal], target);

      detach();
      controller.abort(new Error("boom"));
      assert(!target.signal.aborted);
    });

    test("an already-aborted source fires immediately", () => {
      const target = new AbortController();
      const reason = new Error("pre-aborted");
      const detach = relay([source(reason)], target);

      assert(target.signal.aborted);
      assertStrictEquals(target.signal.reason, reason);
      detach(); // nothing was attached; must not throw
    });
  });

  describe("multiple sources", () => {
    test("the first source to abort wins the target's reason", () => {
      const target = new AbortController();
      const a = new AbortController();
      const b = new AbortController();
      relay([a.signal, b.signal], target);

      const reasonA = new Error("A");
      a.abort(reasonA);
      assert(target.signal.aborted);
      assertStrictEquals(target.signal.reason, reasonA);

      // The `once` listener is spent and the target already aborted: a later
      // source abort changes nothing.
      b.abort(new Error("B"));
      assertStrictEquals(target.signal.reason, reasonA);
    });

    test("detach removes every source listener", () => {
      const target = new AbortController();
      const a = new AbortController();
      const b = new AbortController();
      const detach = relay([a.signal, b.signal], target);

      detach();
      a.abort(new Error("A"));
      b.abort(new Error("B"));
      assert(!target.signal.aborted);
    });

    test("detach after a source fired removes the remaining listeners", () => {
      const target = new AbortController();
      const a = new AbortController();
      const b = new AbortController();
      const detach = relay([a.signal, b.signal], target);

      const reasonA = new Error("A");
      a.abort(reasonA);
      detach(); // a's listener was removed by `once`; b's by the loop
      b.abort(new Error("B"));
      assertStrictEquals(target.signal.reason, reasonA);
    });

    test("an already-aborted source fires immediately, skipping later sources", () => {
      const target = new AbortController();
      const a = new AbortController();
      const reasonB = new Error("pre-aborted B");
      const c = new AbortController();
      const detach = relay([a.signal, source(reasonB), c.signal], target);

      assert(target.signal.aborted);
      assertStrictEquals(target.signal.reason, reasonB);
      // Detach must still remove the listener attached before the aborted source.
      detach();
      a.abort(new Error("A"));
      c.abort(new Error("C"));
      assertStrictEquals(target.signal.reason, reasonB);
    });

    test("null and undefined entries are skipped between live sources", () => {
      const target = new AbortController();
      const a = new AbortController();
      const b = new AbortController();
      relay([null, a.signal, undefined, b.signal], target);

      const reasonB = new Error("B");
      b.abort(reasonB);
      assert(target.signal.aborted);
      assertStrictEquals(target.signal.reason, reasonB);
    });
  });
});

/** Polls until `condition` holds or `timeoutMs` elapses (for the single real-timer smoke test). */
async function waitUntil(condition: () => boolean, timeoutMs = 1_000): Promise<void> {
  const deadline = performance.now() + timeoutMs;
  while (!condition() && performance.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 1));
  }
}

describe("abort.TimeoutWheel", () => {
  describe("firing", () => {
    let clock: FakeRuntime;
    beforeEach(() => {
      clock = new FakeRuntime();
    });

    test("aborts at the deadline with the memoized TimeoutError", () => {
      const wheel = new TimeoutWheel(clock);
      const controller = new AbortController();
      const handle = wheel.schedule(controller, 5);

      assert(!controller.signal.aborted);
      clock.advance(5);

      assert(controller.signal.aborted);
      assertIsError(controller.signal.reason, DOMException, "Signal timed out.");
      assertEquals(controller.signal.reason.name, "TimeoutError");
      // The request path classifies timeouts by reference (`error === timeout.reason`): the
      // abort reason and the handle's reason must be one object, memoized across reads.
      assertStrictEquals(controller.signal.reason, handle.reason);
      assertStrictEquals(handle.reason, handle.reason);
    });

    test("never aborts before the deadline", () => {
      const wheel = new TimeoutWheel(clock);
      const controller = new AbortController();
      wheel.schedule(controller, 40);

      clock.advance(39);
      assert(!controller.signal.aborted);
      clock.advance(1);
      assert(controller.signal.aborted);
    });

    test("same-deadline entries fire in insertion order", () => {
      const wheel = new TimeoutWheel(clock);
      const order: number[] = [];
      for (let i = 0; i < 3; i++) {
        const controller = new AbortController();
        controller.signal.addEventListener("abort", () => order.push(i));
        wheel.schedule(controller, 5);
      }

      clock.advance(5);
      assertEquals(order, [0, 1, 2]);
    });

    test("later deadlines fire later, regardless of schedule order", () => {
      const wheel = new TimeoutWheel(clock);
      const order: string[] = [];
      const slow = new AbortController();
      slow.signal.addEventListener("abort", () => order.push("slow"));
      const fast = new AbortController();
      fast.signal.addEventListener("abort", () => order.push("fast"));

      wheel.schedule(slow, 50);
      wheel.schedule(fast, 5); // earlier than the armed timer: must re-arm
      clock.advance(50);
      assertEquals(order, ["fast", "slow"]);
    });

    test("timeout: 0 fires on a later turn, through the overdue path", () => {
      const wheel = new TimeoutWheel(clock);
      const controller = new AbortController();
      wheel.schedule(controller, 0);

      assert(!controller.signal.aborted); // never synchronously
      clock.advance(1); // the timer wakes up at >= 1 ms with the deadline already in the past
      assert(controller.signal.aborted);
    });

    test("an entry due while the loop was busy fires on the late wake-up", () => {
      const wheel = new TimeoutWheel(clock);
      const controller = new AbortController();
      wheel.schedule(controller, 5);

      clock.advance(30);
      assert(controller.signal.aborted);
    });

    test("a delay beyond 2^31-1 ms fires almost immediately, like the native clamp", () => {
      const wheel = new TimeoutWheel(clock);
      const controller = new AbortController();
      wheel.schedule(controller, 3_000_000_000); // native setTimeout clamps this to ~1 ms

      clock.advance(1);
      assert(controller.signal.aborted);
    });
  });

  describe("disabled and cancelled timeouts", () => {
    let clock: FakeRuntime;
    beforeEach(() => {
      clock = new FakeRuntime();
    });

    test("null disables the timeout: no entry, no timer", () => {
      const wheel = new TimeoutWheel(clock);
      const controller = new AbortController();
      const handle = wheel.schedule(controller, null);

      clock.advance(20);
      assert(!controller.signal.aborted);
      assertEquals(clock.pendingTimers, 0);
      handle.cancel(); // must not throw
      // The lazy reason still exists for reference classification, without any abort.
      assertEquals(handle.reason.name, "TimeoutError");
    });

    test("non-finite values are disabled too", () => {
      const wheel = new TimeoutWheel(clock);
      const a = new AbortController();
      const b = new AbortController();
      wheel.schedule(a, Number.POSITIVE_INFINITY);
      wheel.schedule(b, Number.NaN);

      clock.advance(20);
      assert(!a.signal.aborted);
      assert(!b.signal.aborted);
      assertEquals(clock.pendingTimers, 0);
    });

    test("cancel before the deadline prevents the abort", () => {
      const wheel = new TimeoutWheel(clock);
      const controller = new AbortController();
      const handle = wheel.schedule(controller, 5);
      handle.cancel();

      clock.advance(30);
      assert(!controller.signal.aborted);
    });

    test("double cancel is a no-op", () => {
      const wheel = new TimeoutWheel(clock);
      const controller = new AbortController();
      const handle = wheel.schedule(controller, 5);
      handle.cancel();
      handle.cancel();

      clock.advance(20);
      assert(!controller.signal.aborted);
    });

    test("cancelling a mid-queue entry keeps the head enforced", () => {
      const wheel = new TimeoutWheel(clock);
      const head = new AbortController();
      const tail = new AbortController();
      wheel.schedule(head, 5);
      wheel.schedule(tail, 5_000).cancel(); // mid-queue: the head must still fire on time

      clock.advance(5);
      assert(head.signal.aborted);
      assert(!tail.signal.aborted);
    });

    test("cancelling the head keeps later entries enforced at their own deadlines", () => {
      const wheel = new TimeoutWheel(clock);
      const head = new AbortController();
      const tail = new AbortController();
      wheel.schedule(head, 5).cancel();
      wheel.schedule(tail, 40);

      clock.advance(20);
      assert(!head.signal.aborted);
      assert(!tail.signal.aborted); // re-armed for the new head, not stuck on the old deadline
      clock.advance(20);
      assert(!head.signal.aborted);
      assert(tail.signal.aborted);
    });

    test("scheduling from an abort listener keeps the wheel consistent", () => {
      const wheel = new TimeoutWheel(clock);
      const a = new AbortController();
      const b = new AbortController();
      a.signal.addEventListener("abort", () => wheel.schedule(b, 40)); // re-enters mid-callback
      wheel.schedule(a, 5);

      clock.advance(25);
      assert(a.signal.aborted);
      assert(!b.signal.aborted); // b's 40 ms started when a fired, 5 ms in
      clock.advance(20);
      assert(b.signal.aborted);
    });
  });

  describe("the shared native timer", () => {
    /** Wraps a `FakeRuntime` to record every `setTimeout` delay the wheel schedules. */
    function spyRuntime(clock: FakeRuntime): { delays: number[]; runtime: FakeRuntime } {
      const delays: number[] = [];
      const original = clock.setTimeout.bind(clock);
      clock.setTimeout = (fn, ms) => {
        delays.push(ms);
        return original(fn, ms);
      };
      return { delays, runtime: clock };
    }

    test("sequential timeouts ride one armed timer", () => {
      const { delays, runtime } = spyRuntime(new FakeRuntime());
      const wheel = new TimeoutWheel(runtime);
      const a = new AbortController();
      wheel.schedule(a, 25).cancel(); // queue drains: the armed timer is left stale
      assertEquals(delays.length, 1);

      const b = new AbortController();
      wheel.schedule(b, 25); // covered by the stale timer: no second native timer
      assertEquals(delays.length, 1);

      runtime.advance(50); // the stale timer fires early, re-arms, and serves b at its deadline
      assert(!a.signal.aborted);
      assert(b.signal.aborted);
    });

    test("an earlier-deadline entry re-arms the timer", () => {
      const { delays, runtime } = spyRuntime(new FakeRuntime());
      const wheel = new TimeoutWheel(runtime);
      const slow = new AbortController();
      wheel.schedule(slow, 5_000);
      assertEquals(delays.length, 1);

      const fast = new AbortController();
      wheel.schedule(fast, 5);
      assertEquals(delays.length, 2); // clear + re-arm for the new head

      runtime.advance(5);
      assert(fast.signal.aborted);
      assert(!slow.signal.aborted);
    });

    test("the armed timer fires on the real clock and is unref'd where the platform supports it", async () => {
      const original = globalThis.setTimeout;
      let armed: ReturnType<typeof setTimeout> | undefined;
      globalThis.setTimeout = ((...args: Parameters<typeof setTimeout>): ReturnType<typeof setTimeout> => {
        armed = original(...args);
        return armed;
      }) as typeof setTimeout;
      try {
        const wheel = new TimeoutWheel();
        const controller = new AbortController();
        wheel.schedule(controller, 5);

        // Bun/Node expose hasRef(); where the platform lacks ref semantics there is
        // nothing to assert (the wheel guards the unref call the same way).
        const hasRef = (armed as { hasRef?: () => boolean } | undefined)?.hasRef;
        if (typeof hasRef === "function") assertEquals(hasRef.call(armed), false);

        await waitUntil(() => controller.signal.aborted);
        assert(controller.signal.aborted);
      } finally {
        globalThis.setTimeout = original;
      }
    });
  });

  describe("injected runtime", () => {
    // The wheel reads monotonic time for deadlines and arms its timer through the runtime, so a
    // virtual clock drives it without patching Date.now or the global timer functions.
    let clock: FakeRuntime;
    beforeEach(() => {
      clock = new FakeRuntime();
    });

    test("deadlines track the virtual clock", () => {
      const wheel = new TimeoutWheel(clock);
      const controller = new AbortController();
      wheel.schedule(controller, 5);

      clock.advance(4);
      assert(!controller.signal.aborted);
      clock.advance(1);
      assert(controller.signal.aborted);
      assertEquals(controller.signal.reason.name, "TimeoutError");
      assertEquals(clock.pendingTimers, 0);
    });

    test("a not-yet-due entry survives an early wake-up and is re-armed", () => {
      const wheel = new TimeoutWheel(clock);
      const early = new AbortController();
      const late = new AbortController();
      wheel.schedule(early, 5);
      wheel.schedule(late, 100);

      clock.advance(5); // the shared timer fires for `early`; `late` is not due
      assert(early.signal.aborted);
      assert(!late.signal.aborted);
      assertEquals(clock.pendingTimers, 1);

      clock.advance(95); // the re-armed timer serves `late` at its own deadline
      assert(late.signal.aborted);
      assertEquals(clock.pendingTimers, 0);
    });

    test("cancel on the virtual clock still prevents the abort", () => {
      const wheel = new TimeoutWheel(clock);
      const controller = new AbortController();
      wheel.schedule(controller, 5).cancel();

      clock.advance(1_000);
      assert(!controller.signal.aborted);
      assertEquals(clock.pendingTimers, 0);
    });

    test("stalled-head churn bounds retained entries and releases cancelled controllers", () => {
      const wheel = new TimeoutWheel(clock);
      const head = new AbortController();
      const headHandle = wheel.schedule(head, 10_000);
      // Inspect retention rather than depend on nondeterministic GC or heap-size sampling.
      const storage = wheel as unknown as {
        _entries: ({ target?: AbortController } | undefined)[];
      };
      const cancelled = new AbortController();
      const cancelledHandle = wheel.schedule(cancelled, 20_000);
      const cancelledEntry = storage._entries[1]!;
      const reason = cancelledHandle.reason;
      cancelledHandle.cancel();
      assertStrictEquals(cancelledEntry.target, undefined);

      for (let i = 0; i < 10_000; i++) {
        wheel.schedule(new AbortController(), 20_000 + i).cancel();
      }
      assert(storage._entries.length <= 128, "completed timeouts must not accumulate behind a stalled request");
      assertEquals(storage._entries.filter((entry) => entry?.target !== undefined).length, 1);
      assertEquals(clock.pendingTimers, 1);
      assert(!head.signal.aborted);
      assert(!cancelled.signal.aborted);
      assertStrictEquals(cancelledHandle.reason, reason); // compaction does not invalidate handles
      cancelledHandle.cancel(); // and a retained handle remains idempotent

      clock.advance(10_000);
      assert(head.signal.aborted);
      assertStrictEquals(head.signal.reason, headHandle.reason);
      assertEquals(storage._entries.length, 0);
      assertEquals(clock.pendingTimers, 0);
    });

    test("compaction preserves mixed deadline ordering and equal-deadline FIFO", () => {
      const wheel = new TimeoutWheel(clock);
      const observed: number[] = [];
      const expected: { id: number; deadline: number }[] = [];
      const controllers: AbortController[] = [];
      const handles: ReturnType<TimeoutWheel["schedule"]>[] = [];
      for (let i = 0; i < 512; i++) {
        const controller = new AbortController();
        const deadline = 100 + ((i * 73) % 31);
        controller.signal.addEventListener("abort", () => observed.push(i));
        controllers.push(controller);
        handles.push(wheel.schedule(controller, deadline));
        if (i % 3 === 0) expected.push({ id: i, deadline });
      }
      for (let i = 0; i < handles.length; i++) {
        if (i % 3 !== 0) handles[i].cancel();
      }
      expected.sort((a, b) => a.deadline - b.deadline || a.id - b.id);
      clock.advance(1_000);
      assertEquals(
        observed,
        expected.map(({ id }) => id),
      );
      assertEquals(controllers.filter((controller) => controller.signal.aborted).length, expected.length);
      // Cancelling handles after their entries fired must not corrupt later wheel accounting.
      for (const handle of handles) handle.cancel();
      const later = new AbortController();
      wheel.schedule(later, 5);
      clock.advance(5);
      assert(later.signal.aborted);
      assertEquals(clock.pendingTimers, 0);
    });

    test("callbacks can cancel and schedule while a compacted queue is draining", () => {
      const wheel = new TimeoutWheel(clock);
      const observed: string[] = [];
      const first = new AbortController();
      const skipped = new AbortController();
      const final = new AbortController();
      const reentrant = new AbortController();
      wheel.schedule(first, 5);
      const skippedHandle = wheel.schedule(skipped, 5);
      wheel.schedule(final, 10);
      for (let i = 0; i < 200; i++) wheel.schedule(new AbortController(), 20).cancel();
      first.signal.addEventListener("abort", () => {
        observed.push("first");
        skippedHandle.cancel();
        wheel.schedule(reentrant, 0);
      });
      reentrant.signal.addEventListener("abort", () => observed.push("reentrant"));
      final.signal.addEventListener("abort", () => observed.push("final"));
      clock.advance(10);
      assertEquals(observed, ["first", "reentrant", "final"]);
      assert(!skipped.signal.aborted);
      assertEquals(clock.pendingTimers, 0);
    });

    test("deadlines are monotonic: a wall-clock rollback neither delays nor hastens them", () => {
      const wheel = new TimeoutWheel(clock);
      const controller = new AbortController();
      wheel.schedule(controller, 5);

      clock.setWallTime(clock.now() - 60_000);
      clock.advance(4);
      assert(!controller.signal.aborted);
      clock.setWallTime(clock.now() + 3_600_000);
      assert(!controller.signal.aborted);
      clock.advance(1);
      assert(controller.signal.aborted);
    });
  });
});
