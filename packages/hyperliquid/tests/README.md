# Tests

Test suite for the SDK, run with `bun test`.

## Layout

| Directory          | Covers                                                                                                               |
| ------------------ | -------------------------------------------------------------------------------------------------------------------- |
| `tests/api/`       | The four API clients (info, exchange, explorer, subscription) and their schemas.                                     |
| `tests/core/`      | HyperCore read engine (`CoreReader`, `FreshInfoTransport`, `HyperCoreNodeTransport`, `RegionalBookRelay`, contexts). |
| `tests/security/`  | Security regression tests (decompression caps, redirect blocking, response limits, redaction, network parity).       |
| `tests/signing/`   | Signing: canonicalization, digests, msgpack, keccak, multi-sig, wallets.                                             |
| `tests/transport/` | HTTP and WebSocket transports, plus abort, rate limiting, caching, redaction.                                        |
| `tests/utils/`     | Symbol conversion and decimal formatting.                                                                            |
| `tests/perf/`      | Offline performance suite with its own README, harness, and regression gate.                                         |

## Running

Run these commands from `packages/hyperliquid/`. The workspace root also provides `bun run test`,
`bun run test:offline`, `bun run perf`, and `bun run perf:gate` shortcuts.

```sh
# Whole suite (tests that need live Hyperliquid endpoints require network access)
bun test --parallel --timeout=30000 tests/

# Offline mode: skip every test that talks to a live endpoint (what CI gates on)
HL_OFFLINE=1 bun test --parallel --timeout=30000 tests/

# Performance suite: human-readable table, and the zero-regression gate
bun run perf
bun run perf:gate
```

`test` and `test:offline` in `package.json` are the same invocations as the first two commands above.

Live Info and Subscription tests default to testnet. Their `runTest` helpers accept `isTestnet: false` for
read-only mainnet fixtures; the TWAP history tests use this to cover trigger and stop prices and their statuses.
Exchange tests and subscriptions that create orders use testnet. TWAP integration tests target a $110 notional
to leave room for size rounding above the $100 minimum.

## Conventions

Shared harnesses live at the top level of `tests/` and are prefixed with `_`:

- `_testContext.ts` — minimal stand-in for `Deno.TestContext`; harnesses hand callbacks a `TestContext` whose
  `step()` runs sub-steps inline and prefixes failures with the step path.
- `_offline.ts` — offline-mode detection. `OFFLINE` is `true` when `HL_OFFLINE=1` is set or `--offline` appears on
  the command line (recovered from the OS, because `bun test` does not forward argv to test files). Tests that need a
  live endpoint must consult it and skip.
- `_noCloseEvent.ts` — `bun test` preload (configured in `bunfig.toml`) that deletes the global `CloseEvent` before any
  test file loads, so the whole suite exercises the WebSocket transport's fallback close-event class. The runtime's
  original class stays available to test fakes as `RealCloseEvent`.

The performance suite under `tests/perf/` has its own harness (`_harness.ts`), mock transports (`_helpers.ts`), and
fixtures (`_fixtures.ts`); see `tests/perf/README.md` for its methodology and the baseline-recording workflow.
