import { expect, spyOn, test } from "bun:test";
import { deflateRawSync } from "node:zlib";
import { SubscriptionClient, WebSocketQuota, WebSocketTransport } from "@bloxwap/hyperliquid";
import { pac, type PacEvent } from "@bloxwap/hyperliquid/api/subscription";
import type { ISubscription, ISubscriptionTransport } from "@bloxwap/hyperliquid/transport";
import { _setForceStreamDecompressForTests } from "../../../src/api/subscription/_methods/_base/_decompress.ts";
import { installMockWebSocket, lastMockWebSocket, restoreWebSocket } from "../../perf/_helpers.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";

const sourceFile = new URL("../../../src/api/subscription/_methods/pac.ts", import.meta.url).pathname;
const responseSchema = typeToJsonSchema(sourceFile, "PacEvent");

function compressPac(event: PacEvent): string {
  return Buffer.from(deflateRawSync(Buffer.from(JSON.stringify(event)))).toString("base64");
}

function createTransport(): WebSocketTransport {
  return new WebSocketTransport({ url: "wss://test.local/ws", quota: new WebSocketQuota() });
}

async function drain(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 50));
}

const SAMPLE_SNAPSHOT: PacEvent = [
  [
    "",
    [
      {
        funding: "-0.0001",
        openInterest: "1234.5",
        prevDayPx: "50000.0",
        dayNtlVlm: "1000000.0",
        oraclePx: "50100.0",
        markPx: "50105.0",
        midPx: "50104.5",
        dayBaseVlm: "20.0",
        premium: "0.0001",
        impactPxs: ["50100.0", "50110.0"],
      },
      {
        funding: "0.0",
        openInterest: "0.0",
        prevDayPx: "1.0",
        dayNtlVlm: "0.0",
        oraclePx: "1.0",
        markPx: "1.0",
        midPx: null,
        dayBaseVlm: "0.0",
        premium: null,
        impactPxs: null,
      },
    ],
  ],
  ["xyz", [{ markPx: "145.2", midPx: "145.25" }]],
];

const SAMPLE_DELTA: PacEvent = [
  ["", [{ markPx: "50110.0" }, {}]],
  ["xyz", [{}]],
];

for (const stream of [false, true]) {
  test(`pac fan-out decodes once per frame with deep impactPxs isolation (${stream ? "stream" : "native"})`, async () => {
    installMockWebSocket();
    _setForceStreamDecompressForTests(stream);
    const transport = createTransport();
    const origParse = JSON.parse;
    let decodes = 0;
    const spy = spyOn(JSON, "parse").mockImplementation((text: string, ...args: unknown[]) => {
      if (text.startsWith('[["",')) decodes++;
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
      const rawEvents: PacEvent[] = [];
      const clientEvents: PacEvent[] = [];
      const otherClientEvents: PacEvent[] = [];

      const rawHandle = await pac({ transport }, (ev) => {
        rawEvents.push(ev);
        ev[0]![1][0]!.markPx = "mutated";
        if (ev[0]![1][0]!.impactPxs) ev[0]![1][0]!.impactPxs[0] = "mutated";
      });
      await client.pac((ev) => clientEvents.push(ev));
      await new SubscriptionClient({ transport }).pac((ev) => otherClientEvents.push(ev));

      expect(sent).toEqual(['{"method":"subscribe","subscription":{"type":"pac"}}']);

      socket.serverSend({ channel: "pac", data: compressPac(SAMPLE_SNAPSHOT) });
      socket.serverSend({ channel: "pac", data: compressPac(SAMPLE_DELTA) });
      await drain();

      expect(decodes).toBe(2);
      expect(rawEvents).toHaveLength(2);
      expect(clientEvents).toEqual([SAMPLE_SNAPSHOT, SAMPLE_DELTA]);
      expect(otherClientEvents).toEqual([SAMPLE_SNAPSHOT, SAMPLE_DELTA]);
      expect(clientEvents[0]).not.toBe(otherClientEvents[0]);
      expect(clientEvents[0]![0]![1][0]).not.toBe(otherClientEvents[0]![0]![1][0]);
      expect(clientEvents[0]![0]![1][0]!.impactPxs).not.toBe(otherClientEvents[0]![0]![1][0]!.impactPxs);

      schemaCoverage(responseSchema, clientEvents);

      // Client unsubscribeAll drops both tracked clients while the raw lease stays live.
      await client.unsubscribeAll();
      socket.serverSend({ channel: "pac", data: compressPac(SAMPLE_DELTA) });
      await drain();
      expect(decodes).toBe(3);
      expect(rawEvents).toHaveLength(3);
      expect(clientEvents).toHaveLength(2);
      expect(otherClientEvents).toHaveLength(2);

      await rawHandle.unsubscribe();
      socket.serverSend({ channel: "pac", data: compressPac(SAMPLE_DELTA) });
      await drain();
      expect(decodes).toBe(3);
    } finally {
      spy.mockRestore();
      transport.close();
      _setForceStreamDecompressForTests(false);
      restoreWebSocket();
    }
  });

  test(`pac fan-out gives the original snapshot to the final remaining recipient (${stream ? "stream" : "native"})`, async () => {
    installMockWebSocket();
    _setForceStreamDecompressForTests(stream);
    const transport = createTransport();
    const origParse = JSON.parse;
    let original: PacEvent | undefined;
    const spy = spyOn(JSON, "parse").mockImplementation((text: string) => {
      const parsed = origParse(text);
      if (text.startsWith('[["",')) original = parsed;
      return parsed;
    });
    try {
      await transport.ready();
      const client = new SubscriptionClient({ transport });
      const retireLast = new AbortController();
      let first: PacEvent | undefined;
      let final: PacEvent | undefined;
      let retiredCalls = 0;

      await client.pac((ev) => {
        first = ev;
        ev[0]![1][0]!.markPx = "changed";
        retireLast.abort();
      });
      await client.pac((ev) => {
        final = ev;
      });
      await client.pac(() => retiredCalls++, { signal: retireLast.signal });

      lastMockWebSocket().serverSend({ channel: "pac", data: compressPac(SAMPLE_SNAPSHOT) });
      await drain();

      expect(first).not.toBe(original);
      expect(final).toBe(original);
      expect(final![0]![1][0]!.markPx).toBe("50105.0");
      expect(retiredCalls).toBe(0);
    } finally {
      spy.mockRestore();
      transport.close();
      _setForceStreamDecompressForTests(false);
      restoreWebSocket();
    }
  });
}

test("pac keeps arrival order through corrupt frames and throwing listeners", async () => {
  installMockWebSocket();
  _setForceStreamDecompressForTests(true);
  const transport = createTransport();
  const error = spyOn(console, "error").mockImplementation(() => {});
  try {
    await transport.ready();
    const client = new SubscriptionClient({ transport });
    const observed: string[] = [];
    await client.pac(() => {
      throw new Error("listener failed");
    });
    await client.pac((ev) => {
      observed.push(ev[0]![1][0]!.markPx!);
    });
    const socket = lastMockWebSocket();
    socket.serverSend({ channel: "pac", data: compressPac([["", [{ markPx: "1" }]]]) });
    socket.serverSend({ channel: "pac", data: "invalid" });
    socket.serverSend({ channel: "pac", data: compressPac([["", [{ markPx: "2" }]]]) });
    socket.serverSend({ channel: "pac", data: compressPac([["", [{ markPx: "3" }]]]) });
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

test("pac handles reconnects, separate transports, and pre-aborted / failing subscribe calls", async () => {
  installMockWebSocket();
  const first = createTransport();
  let second: WebSocketTransport | undefined;
  try {
    await first.ready();
    const firstSocket = lastMockWebSocket();
    const a: string[] = [];
    const b: string[] = [];
    await new SubscriptionClient({ transport: first }).pac((ev) => a.push(ev[0]![1][0]!.markPx!));

    second = createTransport();
    await second.ready();
    const secondSocket = lastMockWebSocket();
    await new SubscriptionClient({ transport: second }).pac((ev) => b.push(ev[0]![1][0]!.markPx!));

    firstSocket.serverSend({ channel: "pac", data: compressPac([["", [{ markPx: "1" }]]]) });
    secondSocket.serverSend({ channel: "pac", data: compressPac([["", [{ markPx: "2" }]]]) });
    expect(a).toEqual(["1"]);
    expect(b).toEqual(["2"]);

    first.socket.reconnect();
    await first.ready();
    await drain();
    lastMockWebSocket().serverSend({ channel: "pac", data: compressPac([["", [{ markPx: "3" }]]]) });
    expect(a).toEqual(["1", "3"]);
    expect(b).toEqual(["2"]);
  } finally {
    first.close();
    second?.close();
    restoreWebSocket();
  }

  const rejectingTransport: ISubscriptionTransport = {
    subscribe: () => Promise.reject(new Error("async pac failure")),
  };
  await expect(pac({ transport: rejectingTransport }, () => {})).rejects.toThrow("async pac failure");

  const throwingTransport: ISubscriptionTransport = {
    subscribe: () => {
      throw new Error("sync pac failure");
    },
  };
  expect(() => pac({ transport: throwingTransport }, () => {})).toThrow("sync pac failure");

  // Pre-aborted failureSignal retires the lease before any frame is delivered.
  const failed = new AbortController();
  failed.abort(new Error("already failed"));
  let onFrame: ((event: CustomEvent<string>) => void) | undefined;
  let deliveries = 0;
  const preFailedTransport: ISubscriptionTransport = {
    subscribe: <T>(_ch: string, _payload: unknown, listener: (e: CustomEvent<T>) => void): Promise<ISubscription> => {
      onFrame = listener as (event: CustomEvent<string>) => void;
      return Promise.resolve({ failureSignal: failed.signal, unsubscribe: async () => {} });
    },
  };
  await pac({ transport: preFailedTransport }, () => deliveries++);
  onFrame!(new CustomEvent("pac", { detail: compressPac(SAMPLE_DELTA) }));
  expect(deliveries).toBe(0);
});
