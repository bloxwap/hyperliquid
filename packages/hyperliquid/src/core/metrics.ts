import {
  gossipPriorityAuctionStatus,
  type GossipPriorityAuctionStatusResponse,
} from "../api/info/_methods/gossipPriorityAuctionStatus.ts";
import type { IRequestTransport } from "../transport/_base.ts";
import { resolveRuntime, type Runtime } from "../transport/runtime.ts";

export interface SampleSummary {
  count: number;
  p50: number | undefined;
  p95: number | undefined;
  p99: number | undefined;
}
export class Samples {
  private values: number[] = [];
  private count = 0;
  add(ms: number): void {
    if (!Number.isFinite(ms)) return;
    this.values[this.count++ % 256] = ms;
  }
  summary(): SampleSummary {
    const sorted = this.values.slice().sort((a, b) => a - b);
    const pick = (q: number): number | undefined => sorted[Math.ceil(q * sorted.length) - 1];
    return { count: this.count, p50: pick(0.5), p95: pick(0.95), p99: pick(0.99) };
  }
}

/** Match identical exchange events on a single monotonic clock, independent of wall-clock skew. */
export class EventRace {
  private readonly seen = new Map<string, { first: number; sources: Set<string> }>();
  private readonly sources = new Map<string, { wins: number; lag: Samples; age: Samples }>();
  private readonly clock: Runtime;
  constructor(runtime?: Partial<Runtime>) {
    this.clock = resolveRuntime(runtime);
  }

  record(source: string, eventId: string, sourceTime?: number): void {
    const now = this.clock.monotonicNow();
    let event = this.seen.get(eventId);
    if (!event) {
      if (this.seen.size >= 4096) this.seen.delete(this.seen.keys().next().value!);
      event = { first: now, sources: new Set() };
      this.seen.set(eventId, event);
    }
    if (event.sources.has(source)) return;
    const stats = this.sources.get(source) ?? { wins: 0, lag: new Samples(), age: new Samples() };
    if (!event.sources.size) stats.wins++;
    event.sources.add(source);
    stats.lag.add(now - event.first);
    if (sourceTime !== undefined) stats.age.add(this.clock.now() - sourceTime);
    this.sources.set(source, stats);
  }
  stats(): Array<{ source: string; wins: number; behindFirstMs: SampleSummary; ageMs: SampleSummary }> {
    return Array.from(this.sources, ([source, s]) => ({
      source,
      wins: s.wins,
      behindFirstMs: s.lag.summary(),
      ageMs: s.age.summary(),
    }));
  }
}

/** Read-only comparison of observed node delivery age inside and outside priority slots. */
export class GossipPriorityMonitor {
  private readonly samples = new Map<number, Samples>();
  private status?: GossipPriorityAuctionStatusResponse;
  constructor(
    private readonly transport: IRequestTransport<"info">,
    private readonly ip: string,
  ) {}
  async refresh(signal?: AbortSignal): Promise<GossipPriorityAuctionStatusResponse> {
    const status = await gossipPriorityAuctionStatus({ transport: this.transport }, signal);
    this.status = status;
    return status;
  }
  record(blockTime: number, receivedAt = Date.now()): void {
    if (!this.status) return;
    const [winners, auctions] = this.status;
    const epoch = auctions[0];
    if (
      !epoch ||
      blockTime < epoch.startTimeSeconds * 1000 ||
      blockTime >= (epoch.startTimeSeconds + epoch.durationSeconds) * 1000
    )
      return;
    const slot = (winners as (string | null)[]).indexOf(this.ip);
    const values = this.samples.get(slot) ?? new Samples();
    values.add(receivedAt - blockTime);
    this.samples.set(slot, values);
  }
  stats(): {
    auctions: GossipPriorityAuctionStatusResponse[1] | undefined;
    windows: Array<{ slot: number | null; ageMs: SampleSummary; medianSavingsMs: number | undefined }>;
  } {
    const baseline = this.samples.get(-1)?.summary().p50;
    return {
      auctions: this.status?.[1],
      windows: Array.from(this.samples, ([slot, s]) => {
        const ageMs = s.summary();
        return {
          slot: slot < 0 ? null : slot,
          ageMs,
          medianSavingsMs: baseline === undefined || ageMs.p50 === undefined ? undefined : baseline - ageMs.p50,
        };
      }),
    };
  }
}
