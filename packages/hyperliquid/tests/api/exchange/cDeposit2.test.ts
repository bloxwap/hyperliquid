import { type IRequestTransport, ValidationError } from "@bloxwap/hyperliquid";
import { type CDeposit2Parameters, CDeposit2Request, cDeposit2 } from "@bloxwap/hyperliquid/api/exchange";
import * as v from "valibot";
import { describe, test } from "bun:test";
import { assertRejects, assertThrows } from "@jsr/std__assert";
import { privateKeyToAccount } from "viem/accounts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest, topUpSpot } from "./_t.ts";

runTest({
  name: "cDeposit2",
  codeTestFn: async (_t, exchClient) => {
    const sourceFile = new URL("../../../src/api/exchange/_methods/cDeposit2.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "CDeposit2SuccessResponse");
    const paramsSchema = valibotToJsonSchema(v.omit(v.object(CDeposit2Request.entries.action.entries), ["type"]));

    await topUpSpot(exchClient, "HYPE", "0.00000001");

    const params: CDeposit2Parameters[] = [{ wei: 1 }];

    const data = await Promise.all(params.map((p) => exchClient.cDeposit2(p)));

    schemaCoverage(paramsSchema, params);
    schemaCoverage(responseSchema, data);
  },
});

describe("cDeposit2 (offline)", () => {
  const wallet = privateKeyToAccount("0x0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef");

  test("validates wei >= 1 and accepts expiresAfter", async () => {
    const transport: IRequestTransport = {
      isTestnet: true,
      request: () => Promise.reject(new Error("validation passed")),
    };

    await assertRejects(
      () => cDeposit2({ transport, wallet }, { wei: 1 }, { expiresAfter: Date.now() + 60_000 }),
      Error,
      "validation passed",
    );

    assertThrows(() => cDeposit2({ transport, wallet }, { wei: 0 }), ValidationError, "Invalid value");
  });
});
