import { validatorL1Votes } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "validatorL1Votes",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/validatorL1Votes.ts", import.meta.url).pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "ValidatorL1VotesResponse");

    const data = await Promise.all([client.validatorL1Votes()]);

    schemaCoverage(responseSchema, data, [
      "#/array",
      "#/items/properties/action/anyOf/0",
      "#/items/properties/action/anyOf/1",
      "#/items/properties/action/anyOf/2/properties/O/anyOf/0",
      "#/items/properties/action/anyOf/2/properties/O/anyOf/1",
      "#/items/properties/action/anyOf/2/properties/O/anyOf/2",
      "#/items/properties/action/anyOf/2/properties/O/anyOf/3",
      "#/items/properties/action/anyOf/2/properties/O/anyOf/4",
      "#/items/properties/action/anyOf/2/properties/O/anyOf/5",
      "#/items/properties/action/anyOf/3",
    ]);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "validatorL1Votes",
  method: validatorL1Votes,
  signature: "none",
});
