import { allBorrowLendReserveStates } from "@bloxwap/hyperliquid/api/info";
import { runOfflineMethodTests } from "./_offlineMethodTests.ts";
import { schemaCoverage } from "../_utils/schemaCoverage.ts";
import { typeToJsonSchema } from "../_utils/typeToJsonSchema.ts";
import { runTest } from "./_t.ts";

runTest({
  name: "allBorrowLendReserveStates",
  codeTestFn: async (_t, client) => {
    const sourceFile = new URL("../../../src/api/info/_methods/allBorrowLendReserveStates.ts", import.meta.url)
      .pathname;
    const responseSchema = typeToJsonSchema(sourceFile, "AllBorrowLendReserveStatesResponse");

    const data = await Promise.all([client.allBorrowLendReserveStates()]);

    schemaCoverage(responseSchema, data);
  },
});

// ============================================================
// Offline: request construction, passthrough, and InfoClient wrapper
// ============================================================

runOfflineMethodTests({
  name: "allBorrowLendReserveStates",
  method: allBorrowLendReserveStates,
  signature: "none",
});
