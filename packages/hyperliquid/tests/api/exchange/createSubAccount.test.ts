import { ApiRequestError } from "@bloxwap/hyperliquid";
import { type CreateSubAccountParameters, CreateSubAccountRequest } from "@bloxwap/hyperliquid/api/exchange";
import * as v from "valibot";
import { assertRejects } from "@jsr/std__assert";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "createSubAccount",
  codeTestFn: async (_t, exchClient) => {
    const paramsSchema = valibotToJsonSchema(
      v.omit(v.object(CreateSubAccountRequest.entries.action.entries), ["type"]),
    );

    const params: CreateSubAccountParameters[] = [{ name: String(Date.now()) }];

    await Promise.all(
      params.map((p) =>
        assertRejects(
          async () => {
            await exchClient.createSubAccount(p);
          },
          ApiRequestError,
          "Cannot create sub-accounts until enough volume traded",
        ),
      ),
    );

    schemaCoverage(paramsSchema, params);
  },
});
