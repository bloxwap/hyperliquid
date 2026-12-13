import { ApiRequestError, type IRequestTransport, ValidationError } from "@bloxwap/hyperliquid";
import {
  type GossipPriorityBidParameters,
  GossipPriorityBidRequest,
  gossipPriorityBid,
} from "@bloxwap/hyperliquid/api/exchange";
import * as v from "valibot";
import { describe, test } from "bun:test";
import { assertRejects, assertThrows } from "@jsr/std__assert";
import { privateKeyToAccount } from "viem/accounts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "gossipPriorityBid",
  codeTestFn: async (_t, exchClient) => {
    const paramsSchema = valibotToJsonSchema(
      v.omit(v.object(GossipPriorityBidRequest.entries.action.entries), ["type"]),
    );

    const params: GossipPriorityBidParameters[] = [
      // slotId=0
      { slotId: 0, ip: "1.2.3.4", maxGas: 100_000_000 },
      // slotId=1
      { slotId: 1, ip: "1.2.3.4", maxGas: 100_000_000 },
      // slotId=2
      { slotId: 2, ip: "1.2.3.4", maxGas: 100_000_000 },
    ];

    await Promise.all(
      params.map((p) =>
        assertRejects(
          async () => {
            await exchClient.gossipPriorityBid(p);
          },
          ApiRequestError,
          "Insufficient gas at current auction price.",
        ),
      ),
    );

    schemaCoverage(paramsSchema, params);
  },
});

describe("gossipPriorityBid (offline)", () => {
  const wallet = privateKeyToAccount("0x0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef");

  test("accepts slotId 0..2 and rejects slotId >= 3", async () => {
    const transport: IRequestTransport = {
      isTestnet: true,
      request: () => Promise.reject(new Error("validation passed")),
    };

    for (const slotId of [0, 1, 2]) {
      await assertRejects(
        () => gossipPriorityBid({ transport, wallet }, { slotId, ip: "1.2.3.4", maxGas: 100_000_000 }),
        Error,
        "validation passed",
      );
    }

    assertThrows(
      () => gossipPriorityBid({ transport, wallet }, { slotId: 3, ip: "1.2.3.4", maxGas: 100_000_000 }),
      ValidationError,
      "Invalid value",
    );
  });
});
