/**
 * Inbound Info-response cost: what a caller pays per `InfoClient` read.
 *
 * Every scenario drives a real {@linkcode InfoClient} over {@linkcode MockInfoTransport},
 * which answers from a fixed, realistically sized payload (see `tests/perf/_fixtures.ts`).
 * No network, no clock skew, no server variance — two runs differ only if the SDK did.
 *
 * ## What the numbers include
 *
 * One call costs: valibot validation of the request against its schema, the client's
 * dispatch plumbing, and `JSON.parse` of the response body. Response types in this SDK
 * are type-only — there is no runtime schema pass on the way in — so the inbound half of
 * the cost is the JSON decode, which is why the payload sizes here match mainnet.
 *
 * Results are normalized per *element* (book level, mid, position, asset) rather than per
 * call, so a regression in per-element cost is visible instead of being averaged into one
 * large per-call number.
 * @module
 */

import { InfoClient } from "@bloxwap/hyperliquid";
import { scenario } from "../_harness.ts";
import {
  allMidsFixture,
  BOOK_LEVELS_PER_SIDE,
  clearinghouseStateFixture,
  FIXTURE_USER,
  l2BookFixture,
  metaAndAssetCtxsFixture,
  MIDS_COUNT,
  PERP_COUNT,
  POSITION_COUNT,
} from "../_fixtures.ts";
import { MockInfoTransport } from "../_helpers.ts";

/** Builds an {@linkcode InfoClient} whose transport serves exactly the given payloads. */
function infoClient(payloads: Record<string, unknown>): { client: InfoClient } {
  return { client: new InfoClient({ transport: new MockInfoTransport(payloads) }) };
}

// --- Order book -----------------------------------------------------------
// The hottest read in any trading loop: a full-depth book snapshot, normalized per level.

scenario({
  name: "data/parse_l2_book",
  group: "data",
  description: `InfoClient.l2Book() over a ${BOOK_LEVELS_PER_SIDE}-level-per-side snapshot, per book level`,
  unit: "level",
  unitsPerIteration: BOOK_LEVELS_PER_SIDE * 2,
  iterations: 200,
  setup: () => infoClient({ l2Book: l2BookFixture("BTC") }),
  run: async ({ client }: { client: InfoClient }) => {
    await client.l2Book({ coin: "BTC" });
  },
});

// --- Mids -----------------------------------------------------------------
// A flat map of string values: the cheapest possible payload per element, so this scenario
// is the suite's floor for per-element inbound cost.

scenario({
  name: "data/parse_all_mids",
  group: "data",
  description: `InfoClient.allMids() over ${MIDS_COUNT} coins, per mid`,
  unit: "mid",
  unitsPerIteration: MIDS_COUNT,
  iterations: 100,
  setup: () => infoClient({ allMids: allMidsFixture() }),
  run: async ({ client }: { client: InfoClient }) => {
    await client.allMids();
  },
});

// --- User state -----------------------------------------------------------
// Deeply nested objects (leverage union, cumulative funding) rather than flat strings, and
// the request carries an `Address` refinement — the most validation-heavy request here.

scenario({
  name: "data/parse_clearinghouse_state",
  group: "data",
  description: `InfoClient.clearinghouseState() over ${POSITION_COUNT} open positions, per position`,
  unit: "position",
  unitsPerIteration: POSITION_COUNT,
  iterations: 100,
  setup: () => infoClient({ clearinghouseState: clearinghouseStateFixture() }),
  run: async ({ client }: { client: InfoClient }) => {
    await client.clearinghouseState({ user: FIXTURE_USER });
  },
});

// --- Request validation -----------------------------------------------------
// The request-side half of a call: valibot parse of the params versus the opt-in
// `skipValidation` escape hatch. Normalized per CALL (not per element). The transport answers
// with a tiny `{}` body, so the shared response decode stays far below the ~1 µs request parse
// the pair brackets (a full clearinghouseState fixture costs ~20 µs to decode and buries it).

scenario({
  name: "data/info_request_validated",
  group: "data",
  description: "InfoClient.clearinghouseState() with default validation (valibot parse of the request), per call",
  unit: "request",
  // Sub-microsecond per call: many iterations per sample so timer resolution and JIT
  // tier-up do not dominate (at 200 the pair measured inverted run to run).
  iterations: 5_000,
  samples: 25,
  warmupSamples: 5,
  setup: () => infoClient({ clearinghouseState: {} }),
  run: async ({ client }: { client: InfoClient }) => {
    await client.clearinghouseState({ user: FIXTURE_USER });
  },
});

scenario({
  name: "data/info_request_skip_validation",
  group: "data",
  description: "InfoClient.clearinghouseState() with { skipValidation: true } (no valibot parse), per call",
  unit: "request",
  // Sub-microsecond per call: many iterations per sample so timer resolution and JIT
  // tier-up do not dominate (at 200 the pair measured inverted run to run).
  iterations: 5_000,
  samples: 25,
  warmupSamples: 5,
  setup: () => infoClient({ clearinghouseState: {} }),
  run: async ({ client }: { client: InfoClient }) => {
    await client.clearinghouseState({ user: FIXTURE_USER }, { skipValidation: true });
  },
});

// --- Metadata + contexts --------------------------------------------------
// The largest payload the API serves routinely: full perp metadata plus a context per
// asset, fetched at startup and on every metadata refresh.

scenario({
  name: "data/parse_meta_and_asset_ctxs",
  group: "data",
  description: `InfoClient.metaAndAssetCtxs() over ${PERP_COUNT} assets (meta + context), per asset`,
  unit: "asset",
  unitsPerIteration: PERP_COUNT,
  iterations: 50,
  setup: () => infoClient({ metaAndAssetCtxs: metaAndAssetCtxsFixture() }),
  run: async ({ client }: { client: InfoClient }) => {
    await client.metaAndAssetCtxs();
  },
});

// --- Checksummed address --------------------------------------------------
// `info_request_validated` with the user's address checksummed (mixed case), as wallets and
// block explorers display it. The `Address` leaf lowercases it inline instead of handing the
// whole request to `v.parse`; the gap to `info_request_validated` is that normalization.

scenario({
  name: "data/info_request_checksummed_address",
  group: "data",
  description:
    "InfoClient.clearinghouseState() with a checksummed mixed-case address (lowercased by validation), per call",
  unit: "request",
  iterations: 5_000,
  samples: 25,
  warmupSamples: 5,
  setup: () => infoClient({ clearinghouseState: {} }),
  run: async ({ client }: { client: InfoClient }) => {
    await client.clearinghouseState({ user: "0x563C175E6f11582f65D6d9E360A618699DEe14a9" });
  },
});
