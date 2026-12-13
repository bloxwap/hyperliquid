import { expect, test, spyOn } from "bun:test";
import { deflateRawSync } from "node:zlib";
import { SubscriptionClient, TransportError, type ISubscriptionTransport } from "@bloxwap/hyperliquid";
import { _setForceStreamDecompressForTests } from "../../src/api/subscription/_methods/_base/_decompress.ts";

test("compressed feeds isolate throwing listeners and decode errors, preserving asynchronous delivery order", async () => {
  const listeners = new Map<string, (event: CustomEvent<unknown>) => void>();
  const failures = new Map<string, (e: TransportError) => void>();
  const transport: ISubscriptionTransport = {
    async subscribe(channel, _payload, listener, options) {
      listeners.set(channel, listener as (event: CustomEvent<unknown>) => void);
      if (options?.onError) failures.set(channel, options.onError);
      return {
        unsubscribe: async () => {
          listeners.delete(channel);
        },
      };
    },
  };
  const client = new SubscriptionClient({ transport });
  const emit = (channel: string, detail: unknown) => listeners.get(channel)?.(new CustomEvent(channel, { detail }));
  const zip = (value: unknown) => deflateRawSync(JSON.stringify(value)).toString("base64");
  const logs = spyOn(console, "error").mockImplementation(() => {});
  let errors = 0;
  const throwing = {
    onDecodeError() {
      errors++;
      throw new Error("listener failure");
    },
  };
  try {
    await client.fastAssetCtxs(() => {}, throwing);
    await client.l2({ c: "BTC" }, () => {}, throwing);
    emit("fastAssetCtxs", "!");
    emit("l2", { c: "!" });
    expect(errors).toBe(2);
    const seen: string[] = [];
    await client.pac(() => {
      throw new Error("callback");
    });
    const bad = await client.sac(() => {}, throwing);
    emit("sac", "!");
    await bad.unsubscribe();
    await client.sac((data) => seen.push(data.ETH.markPx!), {
      onDecodeError() {
        errors++;
      },
      onError() {
        errors++;
      },
    });
    expect(errors).toBe(3);
    emit("pac", zip([]));
    emit("pac", "!");
    emit("sac", "!");
    expect(errors).toBe(4);
    _setForceStreamDecompressForTests(true);
    emit("sac", zip({ ETH: { markPx: "1" } }));
    emit("sac", zip({ ETH: { markPx: "2" } }));
    for (let i = 0; i < 100 && seen.length < 2; i++) await Bun.sleep(2);
    expect(seen).toEqual(["1", "2"]);
    failures.get("sac")!(new TransportError("gone"));
    expect(errors).toBe(5);
    emit("sac", zip({ ETH: { markPx: "3" } }));
    expect(seen).toHaveLength(2);
  } finally {
    _setForceStreamDecompressForTests(false);
    logs.mockRestore();
    await client.unsubscribeAll();
  }
});
