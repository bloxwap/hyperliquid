import { expect, spyOn, test } from "bun:test";
import { deflateRawSync } from "node:zlib";
import { SubscriptionClient, WebSocketQuota, WebSocketTransport } from "@bloxwap/hyperliquid";
import { sac, type SacEvent } from "@bloxwap/hyperliquid/api/subscription";
import type { ISubscription, ISubscriptionTransport } from "@bloxwap/hyperliquid/transport";
import { _setForceStreamDecompressForTests } from "../../../src/api/subscription/_methods/_base/_decompress.ts";
import { installMockWebSocket, lastMockWebSocket, restoreWebSocket } from "../../perf/_helpers.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";

const sourceFile = new URL("../../../src/api/subscription/_methods/sac.ts", import.meta.url).pathname;
const responseSchema = typeToJsonSchema(sourceFile, "SacEvent");

function compressSac(event: SacEvent): string {
  return Buffer.from(deflateRawSync(Buffer.from(JSON.stringify(event)))).toString("base64");
}

function createTransport(): WebSocketTransport {
  return new WebSocketTransport({ url: "wss://test.local/ws", quota: new WebSocketQuota() });
}

async function drain(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 50));
}

const SAMPLE_SNAPSHOT: SacEvent = {
  "@1": {
    prevDayPx: "0.25",
    dayNtlVlm: "1000.0",
    markPx: "0.26",
    midPx: "0.265",
    dayBaseVlm: "4000.0",
    circulatingSupply: "1000000.0",
    coin: "@1",
    totalSupply: "1000000.0",
  },
  "@2": {
    prevDayPx: "1.0",
    dayNtlVlm: "0.0",
    markPx: "1.0",
    midPx: null,
    dayBaseVlm: "0.0",
    circulatingSupply: "500.0",
  },
};

const SAMPLE_DELTA: SacEvent = {
  "@1": { markPx: "0.27" },
};

for (const stream of [false, true]) {
  test(`sac fan-out decodes once per frame with mutable isolation (${stream ? "stream" : "native"})`, async () => {
    installMockWebSocket();
    _setForceStreamDecompressForTests(stream);
    const transport = createTransport();
    const origParse = JSON.parse;
    let decodes = 0;
    const spy = spyOn(JSON, "parse").mockImplementation((text: string, ...args: unknown[]) => {
      if (text.startsWith('{"@1":') || text === "{}") decodes++;
      return origParse(text, ...(args as []));
    });
    try {
      await transport.ready();
      const socket = lastMockWebSocket();
      const sent: string[] = [];
      const origSend = socket.send.bind(socket);
      socket.send = (payload) => {
        sent.push(String(payload));
        origSend(payload);
      };

      const client = new SubscriptionClient({ transport });
      const rawEvents: SacEvent[] = [];
      const clientEvents: SacEvent[] = [];
      const otherClientEvents: SacEvent[] = [];

      const rawHandle = await sac({ transport }, (ev) => {
        rawEvents.push(ev);
        if (ev["@1"]) ev["@1"].markPx = "mutated";
      });
      await client.sac((ev) => clientEvents.push(ev));
      await new SubscriptionClient({ transport }).sac((ev) => otherClientEvents.push(ev));

      expect(sent).toEqual(['{"method":"subscribe","subscription":{"type":"sac"}}']);

      socket.serverSend({ channel: "sac", data: compressSac(SAMPLE_SNAPSHOT) });
      socket.serverSend({ channel: "sac", data: compressSac(SAMPLE_DELTA) });
      socket.serverSend({ channel: "sac", data: compressSac({}) });
      await drain();

      expect(decodes).toBe(3);
      expect(rawEvents).toHaveLength(3);
      expect(clientEvents).toEqual([SAMPLE_SNAPSHOT, SAMPLE_DELTA, {}]);
      expect(otherClientEvents).toEqual([SAMPLE_SNAPSHOT, SAMPLE_DELTA, {}]);
      expect(clientEvents[0]).not.toBe(otherClientEvents[0]);
      expect(clientEvents[0]!["@1"]).not.toBe(otherClientEvents[0]!["@1"]);

      schemaCoverage(responseSchema, clientEvents);

      await client.unsubscribeAll();
      socket.serverSend({ channel: "sac", data: compressSac(SAMPLE_DELTA) });
      await drain();
      expect(decodes).toBe(4);
      expect(rawEvents).toHaveLength(4);
      expect(clientEvents).toHaveLength(3);
      expect(otherClientEvents).toHaveLength(3);

      await rawHandle.unsubscribe();
      socket.serverSend({ channel: "sac", data: compressSac(SAMPLE_DELTA) });
      await drain();
      expect(decodes).toBe(4);
    } finally {
      spy.mockRestore();
      transport.close();
      _setForceStreamDecompressForTests(false);
      restoreWebSocket();
    }
  });

  test(`sac fan-out preserves own __proto__ key and delivers original to final recipient (${stream ? "stream" : "native"})`, async () => {
    installMockWebSocket();
    _setForceStreamDecompressForTests(stream);
    const transport = createTransport();
    const origParse = JSON.parse;
    let original: SacEvent | undefined;
    const spy = spyOn(JSON, "parse").mockImplementation((text: string) => {
      const parsed = origParse(text);
      if (text.startsWith('{"@1":')) original = parsed;
      return parsed;
    });
    try {
      await transport.ready();
      const client = new SubscriptionClient({ transport });
      const retireLast = new AbortController();
      let first: SacEvent | undefined;
      let final: SacEvent | undefined;
      let retiredCalls = 0;

      await client.sac((ev) => {
        first = ev;
        ev["@1"]!.markPx = "changed";
        Object.getOwnPropertyDescriptor(ev, "__proto__")!.value.markPx = "changed";
        retireLast.abort();
      });
      await client.sac((ev) => {
        final = ev;
      });
      await client.sac(() => retiredCalls++, { signal: retireLast.signal });

      const payload = origParse('{"@1":{"markPx":"1"},"__proto__":{"markPx":"2"}}');
      const encoded = Buffer.from(deflateRawSync(Buffer.from(JSON.stringify(payload)))).toString("base64");
      lastMockWebSocket().serverSend({ channel: "sac", data: encoded });
      await drain();

      expect(first).not.toBe(original);
      expect(first!["@1"]).not.toBe(original!["@1"]);
      expect(final).toBe(original);
      expect(final!["@1"]!.markPx).toBe("1");
      expect(Object.getOwnPropertyDescriptor(final!, "__proto__")!.value.markPx).toBe("2");
      expect(Object.hasOwn(first!, "__proto__")).toBe(true);
      expect(Object.getPrototypeOf(first!)).toBe(Object.prototype);
      expect(retiredCalls).toBe(0);
    } finally {
      spy.mockRestore();
      transport.close();
      _setForceStreamDecompressForTests(false);
      restoreWebSocket();
    }
  });
}

test("sac keeps arrival order through corrupt frames and throwing listeners", async () => {
  installMockWebSocket();
  _setForceStreamDecompressForTests(true);
  const transport = createTransport();
  const error = spyOn(console, "error").mockImplementation(() => {});
  try {
    await transport.ready();
    const client = new SubscriptionClient({ transport });
    const observed: string[] = [];
    await client.sac(() => {
      throw new Error("listener failed");
    });
    await client.sac((ev) => {
      observed.push(ev["@1"]!.markPx!);
    });
    const socket = lastMockWebSocket();
    socket.serverSend({ channel: "sac", data: compressSac({ "@1": { markPx: "1" } }) });
    socket.serverSend({ channel: "sac", data: "invalid" });
    socket.serverSend({ channel: "sac", data: compressSac({ "@1": { markPx: "2" } }) });
    socket.serverSend({ channel: "sac", data: compressSac({ "@1": { markPx: "3" } }) });
    await drain();

    expect(observed).toEqual(["1", "2", "3"]);
    expect(error.mock.calls.length).toBe(4);
  } finally {
    error.mockRestore();
    transport.close();
    _setForceStreamDecompressForTests(false);
    restoreWebSocket();
  }
});

test("sac handles reconnects, separate transports, and failing subscribe calls", async () => {
  installMockWebSocket();
  const first = createTransport();
  let second: WebSocketTransport | undefined;
  try {
    await first.ready();
    const firstSocket = lastMockWebSocket();
    const a: string[] = [];
    const b: string[] = [];
    await new SubscriptionClient({ transport: first }).sac((ev) => a.push(ev["@1"]!.markPx!));

    second = createTransport();
    await second.ready();
    const secondSocket = lastMockWebSocket();
    await new SubscriptionClient({ transport: second }).sac((ev) => b.push(ev["@1"]!.markPx!));

    firstSocket.serverSend({ channel: "sac", data: compressSac({ "@1": { markPx: "1" } }) });
    secondSocket.serverSend({ channel: "sac", data: compressSac({ "@1": { markPx: "2" } }) });
    expect(a).toEqual(["1"]);
    expect(b).toEqual(["2"]);

    first.socket.reconnect();
    await first.ready();
    await drain();
    lastMockWebSocket().serverSend({ channel: "sac", data: compressSac({ "@1": { markPx: "3" } }) });
    expect(a).toEqual(["1", "3"]);
    expect(b).toEqual(["2"]);
  } finally {
    first.close();
    second?.close();
    restoreWebSocket();
  }

  const rejectingTransport: ISubscriptionTransport = {
    subscribe: () => Promise.reject(new Error("async sac failure")),
  };
  await expect(sac({ transport: rejectingTransport }, () => {})).rejects.toThrow("async sac failure");

  const throwingTransport: ISubscriptionTransport = {
    subscribe: () => {
      throw new Error("sync sac failure");
    },
  };
  expect(() => sac({ transport: throwingTransport }, () => {})).toThrow("sync sac failure");

  // Pre-aborted AbortSignal retires the lease before subscribe resolves.
  const preAborted = new AbortController();
  preAborted.abort();
  let onFrame: ((event: CustomEvent<string>) => void) | undefined;
  let deliveries = 0;
  const transport: ISubscriptionTransport = {
    subscribe: <T>(_ch: string, _payload: unknown, listener: (e: CustomEvent<T>) => void): Promise<ISubscription> => {
      onFrame = listener as (event: CustomEvent<string>) => void;
      return Promise.resolve({ unsubscribe: async () => {} });
    },
  };
  await sac({ transport }, () => deliveries++, { signal: preAborted.signal });
  onFrame!(new CustomEvent("sac", { detail: compressSac(SAMPLE_DELTA) }));
  expect(deliveries).toBe(0);
});
