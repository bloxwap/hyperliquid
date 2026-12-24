import { type CoreBook, type CoreLevel, snapshot } from "./book.ts";
import { TransportError } from "../transport/_base.ts";

/**
 * One HTTP stream per market. Each frame contains a u16 payload length, f64
 * base and new timestamps, two u8 depths and indexed replacements. Decimal
 * strings stay exact. The first frame has a zero base and replaces every level.
 */
function encode(book: CoreBook, base?: CoreBook): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(4096);
  const view = new DataView(out.buffer);
  view.setFloat64(2, base?.time ?? 0);
  view.setFloat64(10, book.time);
  let pos = 20;
  for (const side of [0, 1]) {
    out[18 + side] = book.levels[side].length;
    for (const [index, level] of book.levels[side].entries()) {
      const prev = base?.levels[side][index];
      if (prev && level.n === prev.n && level.px === prev.px && level.sz === prev.sz) continue;
      out[pos++] = side * 20 + index;
      view.setUint32(pos, level.n ?? 0);
      pos += 4;
      for (const value of [level.px, level.sz]) {
        out[pos++] = value.length;
        for (let i = 0; i < value.length; i++) out[pos++] = value.charCodeAt(i);
      }
    }
  }
  view.setUint16(0, pos - 2);
  return out.slice(0, pos);
}

function decode(coin: string, bytes: Uint8Array, prior?: CoreBook): CoreBook {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  const base = view.getFloat64(0),
    time = view.getFloat64(8);
  if (!Number.isSafeInteger(time) || base !== (prior?.time ?? 0) || time <= base)
    throw new TransportError("Regional stream discontinuity");
  const levels: [CoreLevel[], CoreLevel[]] = [[], []];
  for (const side of [0, 1]) {
    const size = bytes[16 + side];
    if (size > 20) throw new TransportError("Invalid regional depth");
    levels[side] = prior?.levels[side].slice(0, size) ?? [];
    levels[side].length = size;
  }
  let pos = 18;
  const read = (): string => {
    const length = bytes[pos++];
    if (!length || pos + length > bytes.length) throw new TransportError("Truncated regional level");
    const value = String.fromCharCode(...bytes.subarray(pos, pos + length));
    pos += length;
    return value;
  };
  while (pos < bytes.length) {
    const slot = bytes[pos++];
    const side = slot < 20 ? 0 : 1,
      index = slot % 20;
    if (slot >= 40 || index >= levels[side].length) throw new TransportError("Invalid level index");
    if (pos + 4 > bytes.length) throw new TransportError("Truncated regional level");
    const n = view.getUint32(pos);
    pos += 4;
    const px = read(),
      sz = read();
    levels[side][index] = n ? { px, sz, n } : { px, sz };
  }
  for (const side of [0, 1]) {
    for (let i = 0; i < levels[side].length; i++) {
      if (levels[side][i] === undefined) throw new TransportError("Incomplete regional snapshot");
    }
  }
  return snapshot({ coin, time, levels });
}

/** Read-only fan-out for a bounded set of public markets, usable in any Fetch server. */
export class RegionalBookRelay {
  private readonly topics = new Map<
    string,
    { book?: CoreBook; clients: Set<ReadableStreamDefaultController<Uint8Array>>; waiting: Set<() => void> }
  >();
  constructor(
    markets: readonly string[],
    private readonly maxAgeMs = 2000,
    private readonly maxClients = 1024,
  ) {
    if (!Number.isFinite(maxAgeMs) || maxAgeMs < 0) throw new RangeError("Invalid relay age");
    if (!Number.isSafeInteger(maxClients) || maxClients < 1) throw new RangeError("Invalid relay client limit");
    for (const market of markets) this.topics.set(market, { clients: new Set(), waiting: new Set() });
  }
  publish(data: CoreBook): boolean {
    const topic = this.topics.get(data.coin);
    if (
      !topic ||
      data.time <= (topic.book?.time ?? 0) ||
      Date.now() - data.time > this.maxAgeMs ||
      data.time > Date.now() + 1000
    )
      return false;
    const book = snapshot(data);
    const delta = encode(book, topic.book);
    topic.book = book;
    for (const client of [...topic.clients]) {
      try {
        if ((client.desiredSize ?? 0) <= 0) {
          topic.clients.delete(client);
          client.error(new TransportError("Slow regional consumer"));
        } else client.enqueue(delta);
      } catch {
        topic.clients.delete(client);
      }
    }
    for (const ready of topic.waiting) ready();
    return true;
  }
  /**
   * Hold a cold GET for up to timeoutMs (default 3000) so the first snapshot
   * can start the stream on the same connection. Aborts, timeouts and excess
   * waiters (more than 256 per market) get 503. Warm streams start immediately.
   */
  async respondWhenReady(
    coin: string,
    { timeoutMs = 3000, signal }: { timeoutMs?: number; signal?: AbortSignal } = {},
  ): Promise<Response> {
    if (!Number.isFinite(timeoutMs) || timeoutMs < 0) throw new RangeError("Invalid relay timeout");
    if (signal?.aborted) return new Response(null, { status: 503 });
    const response = this.respond(coin);
    if (response.status !== 503 || !timeoutMs) return response;
    const waiting = this.topics.get(coin)!.waiting;
    if (waiting.size >= 256) return response;
    await new Promise<void>((resolve) => {
      const finish = (): void => {
        clearTimeout(timer);
        signal?.removeEventListener("abort", finish);
        waiting.delete(finish);
        resolve();
      };
      const timer = setTimeout(finish, timeoutMs);
      signal?.addEventListener("abort", finish, { once: true });
      waiting.add(finish);
    });
    if (signal?.aborted || !this.topics.has(coin)) return response;
    return this.respond(coin);
  }
  respond(coin: string): Response {
    const topic = this.topics.get(coin);
    if (!topic) return new Response(null, { status: 404 });
    const book = topic.book;
    if (!book || Date.now() - book.time > this.maxAgeMs || topic.clients.size >= this.maxClients)
      return new Response(null, { status: 503 });
    let controller: ReadableStreamDefaultController<Uint8Array>;
    const body = new ReadableStream<Uint8Array>(
      {
        start(c: ReadableStreamDefaultController<Uint8Array>): void {
          controller = c;
          topic.clients.add(c);
          c.enqueue(encode(book));
        },
        cancel(): void {
          topic.clients.delete(controller);
        },
      },
      { highWaterMark: 32 },
    );
    return new Response(body, {
      headers: {
        "Content-Type": "application/vnd.hypercore.book-v1",
        "Cache-Control": "no-store, no-transform",
        "X-Accel-Buffering": "no",
      },
    });
  }
  close(): void {
    for (const topic of this.topics.values()) {
      for (const ready of topic.waiting) ready();
      for (const client of topic.clients) {
        try {
          client.close();
        } catch {
          // Ignore already-closed stream controllers so sibling subscribers still close cleanly.
        }
      }
    }
    this.topics.clear();
  }
}

/** Decode an origin or regional relay stream, verifying the base timestamp of every delta. */
export async function* regionalBooks(coin: string, response: Response): AsyncGenerator<CoreBook> {
  if (!response.ok || !response.body || response.headers.get("content-type") !== "application/vnd.hypercore.book-v1") {
    await response.body?.cancel();
    throw new TransportError(`Regional stream unavailable (${response.status})`);
  }
  const reader = response.body.getReader();
  let buffer: Uint8Array = new Uint8Array();
  let prior: CoreBook | undefined;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      if (buffer.length) {
        const joined = new Uint8Array(buffer.length + value.length);
        joined.set(buffer);
        joined.set(value, buffer.length);
        buffer = joined;
      } else buffer = value;
      while (buffer.length >= 2) {
        const len = buffer[0] * 256 + buffer[1];
        if (len < 18 || len > 4094) throw new TransportError("Invalid regional frame size");
        if (buffer.length < len + 2) break;
        prior = decode(coin, buffer.subarray(2, len + 2), prior);
        buffer = buffer.subarray(len + 2);
        yield prior;
      }
    }
    if (buffer.length) throw new TransportError("Truncated regional stream");
  } finally {
    await reader.cancel();
    reader.releaseLock();
  }
}
