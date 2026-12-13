/** Continuous matched-event probe. B URLs can contain credentials and are never logged. */
import { EventRace, SubscriptionClient, WebSocketTransport } from "../src/mod.ts";
const coin = process.env.HL_COIN ?? "BTC";
const urls = [process.env.HL_AB_A_WS, process.env.HL_AB_B_WS];
if (!urls[1]) throw new Error("Set HL_AB_B_WS");
const race = new EventRace();
const transports = urls.map((url) => new WebSocketTransport({ url }));
const close = () => {
  for (const transport of transports) transport.close();
};
try {
  await Promise.all(
    transports.map(async (transport, i) => {
      const client = new SubscriptionClient({ transport });
      await client.bbo(
        { coin },
        (event) => {
          race.record(
            i === 0 ? "A" : "B",
            JSON.stringify([coin, event.time, ...event.bbo.map((level) => level && [level.px, level.sz, level.n])]),
            event.time,
          );
        },
        {
          onError: () => {
            console.error("A feed stopped");
            shutdown();
          },
        },
      );
    }),
  );
  const report = () => console.log(JSON.stringify({ at: new Date().toISOString(), coin, sources: race.stats() }));
  const timer = setInterval(report, 10000);
  function shutdown() {
    clearInterval(timer);
    report();
    close();
  }
  process.once("SIGINT", shutdown);
  process.once("SIGTERM", shutdown);
} catch {
  close();
  throw new Error("Could not start both feeds");
}
