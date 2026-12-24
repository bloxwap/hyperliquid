/**
 * Offline unit tests for the Tier 2 loopback benchmark primitives in `.dev/perf/_loopbackServer.ts`
 * and `.dev/perf/loopback_load.ts`.
 *
 * Exercises RFC 6455 frame encoding, percentile / linear heap-slope statistics, event-loop lag
 * probing, and report rendering without opening any network or loopback sockets so `test:offline`
 * passes inside strict sandboxes.
 * @module
 */

import { test } from "bun:test";
import { assert, assertEquals } from "@jsr/std__assert";
import { encodeWsCloseFrame, encodeWsFrame, encodeWsTextFrame } from "../../.dev/perf/_loopbackServer.ts";
import {
  EventLoopProbe,
  linearSlopeMBPerMin,
  type LoopbackReport,
  percentile,
  renderLoopbackReport,
} from "../../.dev/perf/loopback_load.ts";

test("RFC 6455 frame encoder handles 7-bit, 16-bit, and 64-bit payload lengths", () => {
  // Small (< 126 bytes): 2-byte header, FIN=1, opcode=1 (text), unmasked.
  const small = encodeWsTextFrame("hello");
  assertEquals(small[0], 0x81);
  assertEquals(small[1], 5);
  assertEquals(small.subarray(2).toString("utf8"), "hello");

  // Medium (126..65535 bytes): 4-byte header (marker 126 + uint16BE).
  const mediumPayload = "a".repeat(300);
  const medium = encodeWsTextFrame(mediumPayload);
  assertEquals(medium[0], 0x81);
  assertEquals(medium[1], 126);
  assertEquals(medium.readUInt16BE(2), 300);
  assertEquals(medium.subarray(4).toString("utf8"), mediumPayload);

  // Large (> 65535 bytes): 10-byte header (marker 127 + uint64BE).
  const largePayload = Buffer.alloc(70_000, 0x42);
  const large = encodeWsFrame(0x2, largePayload);
  assertEquals(large[0], 0x82);
  assertEquals(large[1], 127);
  assertEquals(Number(large.readBigUInt64BE(2)), 70_000);
  assertEquals(large.length, 10 + 70_000);

  // Close frame: opcode 0x8 + 2-byte status code + UTF-8 reason.
  const close = encodeWsCloseFrame(1000, "Expired");
  assertEquals(close[0], 0x88);
  assertEquals(close[1], 2 + 7);
  assertEquals(close.readUInt16BE(2), 1000);
  assertEquals(close.subarray(4).toString("utf8"), "Expired");
});

test("percentile and linearSlopeMBPerMin compute expected statistics", () => {
  assertEquals(percentile([], 0.5), 0);
  assertEquals(percentile([10, 20, 30, 40, 50], 0.5), 30);
  assertEquals(percentile([50, 10, 40, 20, 30], 0.99), 50);

  // 0.5 MB/sec growth = 30 MB/min slope.
  assertEquals(
    linearSlopeMBPerMin([
      { tSec: 1, heapMB: 10.0 },
      { tSec: 2, heapMB: 10.5 },
      { tSec: 3, heapMB: 11.0 },
      { tSec: 4, heapMB: 11.5 },
    ]),
    30,
  );
  // Flat memory produces 0 MB/min slope.
  assertEquals(
    linearSlopeMBPerMin([
      { tSec: 1, heapMB: 12 },
      { tSec: 2, heapMB: 12 },
      { tSec: 3, heapMB: 12 },
    ]),
    0,
  );
  assertEquals(linearSlopeMBPerMin([{ tSec: 1, heapMB: 12 }]), 0);
});

test("EventLoopProbe collects drift samples and stops cleanly", async () => {
  const probe = new EventLoopProbe(5);
  probe.start();
  let summary: ReturnType<EventLoopProbe["stop"]>;
  try {
    const deadline = performance.now() + 2_000;
    while (probe.samples < 1 && performance.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    summary = probe.stop();
  } finally {
    probe.stop();
  }
  assert(summary.samples >= 1, `expected at least 1 probe sample, got ${summary.samples}`);
  assert(summary.p50Ms >= 0 && summary.p99Ms >= summary.p50Ms && summary.maxMs >= summary.p99Ms);
});

test("renderLoopbackReport formats suites and SLO table cleanly", () => {
  const report: LoopbackReport = {
    schema: 1,
    meta: {
      runtime: "Bun 1.4.4",
      cpu: "test-cpu",
      os: "darwin arm64",
      date: "2026-12-08T00:00:00.000Z",
      quick: true,
      soakSec: 3,
    },
    results: { connect: { warmConnectP50Ms: 0.4 } },
    slos: [
      { suite: "connect", name: "warm_connect_p95_ms", passed: true, actual: "0.9 ms", budget: "<= 50 ms" },
      { suite: "soak", name: "zero_table_leaks", passed: false, actual: "2 leaked", budget: "0" },
    ],
    passed: false,
  };
  const rendered = renderLoopbackReport(report);
  assert(rendered.includes("## connect"));
  assert(rendered.includes("PASS") && rendered.includes("FAIL"));
  assert(rendered.includes("OVERALL: FAIL"));
});
