import { ApiRequestError } from "@bloxwap/hyperliquid";
import { type ValidatorL1StreamParameters, ValidatorL1StreamRequest } from "@bloxwap/hyperliquid/api/exchange";
import * as v from "valibot";
import { assertRejects } from "@jsr/std__assert";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { valibotToJsonSchema } from "../_utils/valibotToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "validatorL1Stream",
  codeTestFn: async (_t, exchClient) => {
    const paramsSchema = valibotToJsonSchema(
      v.omit(v.object(ValidatorL1StreamRequest.entries.action.entries), ["type"]),
    );

    const params: ValidatorL1StreamParameters[] = [{ riskFreeRate: "0.05" }];

    await Promise.all(
      params.map((p) =>
        assertRejects(
          async () => {
            await exchClient.validatorL1Stream(p);
          },
          ApiRequestError,
          "Unknown validator",
        ),
      ),
    );

    schemaCoverage(paramsSchema, params);
  },
});
