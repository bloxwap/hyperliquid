/**
 * Time until the first usable book over loopback TCP, including reader setup and recovery.
 * Run with bun .dev/perf/core_connectivity.ts or node --experimental-transform-types .dev/perf/core_connectivity.ts.
 */
import { setTimeout as sleep } from "node:timers/promises";
import { CoreReader } from "../../src/core/reader.ts";
import { HttpTransport } from "../../src/transport/http/mod.ts";
import { WebSocketQuota, WebSocketTransport } from "../../src/transport/websocket/mod.ts";
import { LoopbackServer } from "./_loopbackServer.ts";

const backupDelayMs = 150;
const samples = 7;

function marketServer(delayMs = 0) {
  return new LoopbackServer({
    onWsMessage(conn, text) {
      const { method, subscription } = JSON.parse(text);
      if (method !== "subscribe") return;
      const confirm = () => {
        conn.sendText(JSON.stringify({ channel: "subscriptionResponse", data: { method, subscription } }));
        if (subscription.type === "l2") {
          const s = { coin: "BTC", time: Date.now(), levels: [[], []] };
          conn.sendText(JSON.stringify({ channel: "l2", data: { s } }));
        }
      };
      if (delayMs) setTimeout(confirm, delayMs);
      else confirm();
      return true;
    },
  });
}

function socket(server: LoopbackServer) {
  return new WebSocketTransport({
    url: server.wsUrl,
    quota: new WebSocketQuota({ maxConnectionAttemptsPerMinute: null }),
    reconnect: { stableTimeout: 50 },
  });
}

function report(scenario: string, values: number[]) {
  values.sort((a, b) => a - b);
  console.log(scenario, {
    samples: values.length,
    medianMs: values[Math.floor(values.length / 2)].toFixed(2),
    maxMs: values.at(-1)!.toFixed(2),
  });
}

// Use a new origin for each pair so earlier tests cannot populate its pool.
for (const first of ["HEAD", "POST"]) {
  const server = new LoopbackServer();
  await server.start();
  try {
    const http = new HttpTransport({ apiUrl: server.httpUrl });
    const read = () => http.request("info", { type: "allMids" });
    if (first === "HEAD") await http.warmup();
    else await read();
    await sleep(10);
    await read();
    console.log(`${first} then POST`, { requests: server.httpRequestCount, tcpConnections: server.tcpConnectionCount });
  } finally {
    await server.close();
  }
}

const primary = marketServer();
const backup = marketServer(backupDelayMs);
await Promise.all([primary.start(), backup.start()]);
try {
  const transport = socket(primary);
  try {
    const reader = await CoreReader.create({ transport, markets: ["BTC"], prices: false });
    let book = await reader.book("BTC", {});
    const rotations: number[] = [];
    for (let i = 0; i < samples; i++) {
      await sleep(70);
      const start = performance.now();
      primary.lastConnection!.cleanRotate();
      book = await reader.book("BTC", { afterTime: book.time });
      rotations.push(performance.now() - start);
    }
    report("Clean rotation to next BTC snapshot", rotations);
    await reader.close();
  } finally {
    transport.close();
  }
  for (const startup of ["all", "first"] as const) {
    const times: number[] = [];
    for (let i = 0; i < samples; i++) {
      const start = performance.now();
      const transport = socket(primary);
      const standby = socket(backup);
      try {
        const reader = await CoreReader.create({
          transport,
          backups: [{ name: "backup", transport: standby }],
          markets: ["BTC"],
          prices: false,
          startup,
        });
        await reader.book("BTC", {});
        times.push(performance.now() - start);
        // Let the slower feed finish before tearing down the sockets.
        if (startup === "first") await sleep(backupDelayMs + 20);
        await reader.close();
      } finally {
        transport.close();
        standby.close();
      }
    }
    report(`Startup ${startup} with ${backupDelayMs} ms backup delay`, times);
  }
} finally {
  await Promise.all([primary.close(), backup.close()]);
}
