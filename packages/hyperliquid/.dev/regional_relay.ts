/** Read-only origin or regional replica. Configure a bounded market list and a bearer token. */
import { CoreReader, RegionalBookRelay, WebSocketTransport, regionalBooks } from "../src/mod.ts";

const token = process.env.HL_RELAY_TOKEN;
if (!token) throw new Error("Set HL_RELAY_TOKEN");
const origin = process.env.HL_RELAY_ORIGIN;
const markets = new Set(
  (process.env.HL_MARKETS ?? "BTC,ETH")
    .split(",")
    .map((m) => m.trim())
    .filter(Boolean),
);
const relay = new RegionalBookRelay([...markets]);
const stop = new AbortController();
const socket = origin ? undefined : new WebSocketTransport();
const readers = new Map<string, Promise<CoreReader>>();
const serving = new Set<string>();

async function replicate(coin: string) {
  while (!stop.signal.aborted) {
    const controller = new AbortController();
    const reset = () => setTimeout(() => controller.abort(), 10000);
    let deadline = reset();
    try {
      const response = await fetch(new URL(`/books/${encodeURIComponent(coin)}`, origin), {
        headers: { Authorization: `Bearer ${token}` },
        redirect: "error",
        signal: AbortSignal.any([stop.signal, controller.signal]),
      });
      for await (const book of regionalBooks(coin, response)) {
        clearTimeout(deadline);
        deadline = reset();
        relay.publish(book);
      }
    } catch {
      /* A new connection always starts with a full snapshot. */
    } finally {
      clearTimeout(deadline);
    }
    if (!stop.signal.aborted) await Bun.sleep(1000);
  }
}

const server = Bun.serve({
  hostname: process.env.HL_RELAY_HOST ?? "127.0.0.1",
  port: Number(process.env.PORT ?? 8788),
  idleTimeout: 30,
  fetch(request) {
    if (request.method !== "GET" || request.headers.get("authorization") !== `Bearer ${token}`)
      return new Response(null, { status: 403 });
    const path = new URL(request.url).pathname;
    if (!path.startsWith("/books/")) return new Response(null, { status: 404 });
    let coin: string;
    try {
      coin = decodeURIComponent(path.slice(7));
    } catch {
      return new Response(null, { status: 400 });
    }
    if (!markets.has(coin)) return new Response(null, { status: 404 });
    // Promote a configured market on its first request and keep one warm replica.
    if (!serving.has(coin)) {
      serving.add(coin);
      if (socket) {
        const task = CoreReader.create({
          transport: socket,
          markets: [coin],
          prices: false,
          onBook: ({ data }) => {
            relay.publish(data);
          },
        });
        readers.set(coin, task);
        void task.catch(() => {
          serving.delete(coin);
          readers.delete(coin);
        });
      } else void replicate(coin);
    }
    return relay.respondWhenReady(coin, { signal: request.signal });
  },
});
console.log("Read-only book relay listening on", server.url.origin);
async function close() {
  stop.abort();
  relay.close();
  socket?.close();
  await Promise.allSettled([...readers.values()].map(async (r) => (await r).close()));
  await server.stop(true);
}
process.once("SIGTERM", close);
process.once("SIGINT", close);
