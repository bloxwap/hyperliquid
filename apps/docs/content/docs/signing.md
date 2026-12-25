---

title: Signing
description: Sign Hyperliquid actions, manage nonces, support wallets, and configure optional signing accelerators.
---

# Signing

Low-level signing helpers from `@bloxwap/hyperliquid/signing` for building signed
[EIP-712](https://eips.ethereum.org/EIPS/eip-712) payloads outside [`ExchangeClient`](clients.md#exchange-endpoint) —
for custom integrations or actions not yet covered by the high-level client.

## How signing works

Hyperliquid has two signing flows depending on the action type:

|                      | L1 actions                      | User-signed actions                           |
| -------------------- | ------------------------------- | --------------------------------------------- |
| **Examples**         | Trading and position management | Fund movements and account security           |
| **EIP-712 domain**   | `Exchange`, chain ID `1337`     | `HyperliquidSignTransaction`, user's chain ID |
| **What gets signed** | Action hash as `connectionId`   | Action fields directly                        |

### L1 action

The action is never signed directly. Instead, a **phantom agent** is constructed:

1. [Msgpack](https://msgpack.org/)-encode the action object (field order matters — the expected order varies by action
   type)
2. Append the [nonce](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/nonces-and-api-wallets) as
   uint64 big-endian (8 bytes)
3. Append a [vault](https://hyperliquid.gitbook.io/hyperliquid-docs/hypercore/vaults) marker: `0x01` + 20-byte vault
   address, or `0x00` if none
4. If
   [`expiresAfter`](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#expires-after)
   is set, append `0x00` + the timestamp as uint64 big-endian
5. [Keccak-256](https://en.wikipedia.org/wiki/SHA-3#Instances) hash the concatenated bytes. This is the `connectionId`
6. Sign an EIP-712 message with:
   - Domain: `{ name: "Exchange", version: "1", chainId: 1337, verifyingContract: 0x0...0 }`
   - Type: `Agent { source: string, connectionId: bytes32 }`
   - Message: `{ source: "a" (mainnet) or "b" (testnet), connectionId }` where `connectionId` is the hash from step 5
7. Send `{ action, signature: { r, s, v }, nonce }` to the
   [exchange endpoint](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint)

Chain ID `1337` is hardcoded and doesn't depend on the wallet's network. The phantom agent construct means the validator
recovers the signer from the `Agent` message, then verifies that the `connectionId` matches the action hash.

### User-signed action

The action fields are placed directly into the EIP-712 message, with no hashing or phantom agent:

1. Each action type defines its own
   [typed data](https://eips.ethereum.org/EIPS/eip-712#definition-of-typed-structured-data-𝕊) structure (e.g.,
   `HyperliquidTransaction:ApproveAgent`)
2. Sign an EIP-712 message with:
   - Domain:
     `{ name: "HyperliquidSignTransaction", version: "1", chainId: <signatureChainId>, verifyingContract: 0x0...0 }`
   - Type and message: defined per action
3. Send `{ action, signature: { r, s, v }, nonce }` to the exchange endpoint

The `signatureChainId` field in the action (hex, such as `"0x66eee"`) sets the EIP-712 domain chain ID.

### Shared rules

Both flows produce the same envelope: `{ action, signature, nonce }`.

The signature is ECDSA `{ r, s, v }` with `v` equal to `27` or `28` — wallets that return a raw recovery value of
`0`/`1` are normalized by the SDK.

The nonce is a unix millisecond timestamp. Hyperliquid stores the 100 highest nonces per signer: a new one must be
larger than the smallest stored, never repeat, and fall within `(T - 2 days, T + 1 day)` of the block timestamp. See
[Nonces](https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/nonces-and-api-wallets).

#### Operational nonce rules

- **One signer = one realm.** The default nonce manager is a single map per signer address and network, stored on
  `globalThis`. Every `ExchangeClient` and every copy of the SDK loaded in that realm (duplicate package versions,
  ESM and CJS in one bundle) share it, so two clients for the same key do not emit the same millisecond nonce.
- **Processes and workers do not share it.** Each OS process and each worker thread has its own realm. A replica
  or worker that signs for the same wallet needs its own API wallet, or one `nonceManager` coordinated outside the
  process (for example Redis). Otherwise the processes emit colliding nonces, or nonces that fall outside the
  100-highest window the exchange tracks, and get rejected.
- **Custom nonces are millisecond timestamps.** A `nonceManager` result and `expiresAfter` must be safe-integer
  milliseconds inside the protocol window `(now - 2 days, now + 1 day)` (`expiresAfter` also has to be in the
  future and under one day ahead). Seconds, fractions, and out-of-window values throw `HyperliquidError` before
  signing, in every dispatch mode, including `skipValidation`.
- **Restarts after running ahead of wall-clock.** Under burst load the built-in manager issues `last + 1`, running
  ahead of `Date.now()`. A restarted process re-derives nonces from the wall clock, so until real time catches up
  with the previously issued nonces the exchange can reject fresh requests.

Hex is case-sensitive for signing. The SDK lowercases the values it generates (wallet addresses, multi-sig fields); any
hex you place into an action yourself must already be lowercase, or the signature won't verify server-side.

## L1 actions

The action is hashed, not signed directly — its key order is what the signature commits to, so build it in schema order
(see [L1 action](#l1-action)), or let [`canonicalize`](#canonicalize) build it for you.

Three optional parameters:

- `isTestnet` — switch the EIP-712 source to the testnet (`"b"` instead of `"a"`).
- `vaultAddress` — sign through a vault; folded into the hash.
- `expiresAfter` — reject the action after this timestamp; folded into the hash.

<details>
<summary>viem</summary>

```ts
import { signL1Action } from "@bloxwap/hyperliquid/signing";
import { privateKeyToAccount } from "viem/accounts";

const wallet = privateKeyToAccount("0x...");

const action = { type: "cancel", cancels: [{ a: 0, o: 12345 }] };
const nonce = Date.now();

const signature = await signL1Action({ wallet, action, nonce });

await fetch("https://api.hyperliquid.xyz/exchange", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ action, signature, nonce }),
});
```

</details>

<details>
<summary>Browser (viem)</summary>

```ts
import { signL1Action } from "@bloxwap/hyperliquid/signing";
import { createWalletClient, custom } from "viem";
import { arbitrum } from "viem/chains";

const [account] = (await window.ethereum!.request({ method: "eth_requestAccounts" })) as `0x${string}`[];
const wallet = createWalletClient({ account, chain: arbitrum, transport: custom(window.ethereum!) });

const action = { type: "cancel", cancels: [{ a: 0, o: 12345 }] };
const nonce = Date.now();

const signature = await signL1Action({ wallet, action, nonce });

await fetch("https://api.hyperliquid.xyz/exchange", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ action, signature, nonce }),
});
```

</details>

<details>
<summary>Custom</summary>

```ts
import { signL1Action } from "@bloxwap/hyperliquid/signing";
import type { AbstractViemLocalAccount } from "@bloxwap/hyperliquid/signing";

const wallet: AbstractViemLocalAccount = {
  address: "0x...",
  async signTypedData({ domain, types, primaryType, message }) {
    // Your EIP-712 signing logic (HSM, MPC, remote signer, etc.)
    return "0x...";
  },
};

const action = { type: "cancel", cancels: [{ a: 0, o: 12345 }] };
const nonce = Date.now();

const signature = await signL1Action({ wallet, action, nonce });

await fetch("https://api.hyperliquid.xyz/exchange", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ action, signature, nonce }),
});
```

</details>

## User-signed actions

The action fields are signed directly as EIP-712 typed data (see [user-signed action](#user-signed-action)) — no
hashing, so you must hand it the `types` that match the action.

Each action type has its own types, exported from `@bloxwap/hyperliquid/api/exchange` under the convention
`PascalCase(actionType) + "Types"` — `ApproveAgentTypes` for `approveAgent`, `Withdraw3Types` for `withdraw3`, and so
on.

<details>
<summary>viem</summary>

```ts
import { signUserSignedAction } from "@bloxwap/hyperliquid/signing";
import { ApproveAgentTypes } from "@bloxwap/hyperliquid/api/exchange";
import { privateKeyToAccount } from "viem/accounts";

const wallet = privateKeyToAccount("0x...");

const action = {
  type: "approveAgent",
  signatureChainId: "0x66eee" as const,
  hyperliquidChain: "Mainnet", // or "Testnet"
  agentAddress: "0x...",
  agentName: "Agent",
  nonce: Date.now(),
};

const signature = await signUserSignedAction({ wallet, action, types: ApproveAgentTypes });

await fetch("https://api.hyperliquid.xyz/exchange", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ action, signature, nonce: action.nonce }),
});
```

</details>

<details>
<summary>Browser (viem)</summary>

```ts
import { signUserSignedAction } from "@bloxwap/hyperliquid/signing";
import { ApproveAgentTypes } from "@bloxwap/hyperliquid/api/exchange";
import { createWalletClient, custom } from "viem";
import { arbitrum } from "viem/chains";

const [account] = (await window.ethereum!.request({ method: "eth_requestAccounts" })) as `0x${string}`[];
const wallet = createWalletClient({ account, chain: arbitrum, transport: custom(window.ethereum!) });

const action = {
  type: "approveAgent",
  signatureChainId: "0x66eee" as const,
  hyperliquidChain: "Mainnet", // or "Testnet"
  agentAddress: "0x...",
  agentName: "Agent",
  nonce: Date.now(),
};

const signature = await signUserSignedAction({ wallet, action, types: ApproveAgentTypes });

await fetch("https://api.hyperliquid.xyz/exchange", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ action, signature, nonce: action.nonce }),
});
```

</details>

<details>
<summary>Custom</summary>

```ts
import { signUserSignedAction } from "@bloxwap/hyperliquid/signing";
import { ApproveAgentTypes } from "@bloxwap/hyperliquid/api/exchange";
import type { AbstractViemLocalAccount } from "@bloxwap/hyperliquid/signing";

const wallet: AbstractViemLocalAccount = {
  address: "0x...",
  async signTypedData({ domain, types, primaryType, message }) {
    // Your EIP-712 signing logic (HSM, MPC, remote signer, etc.)
    return "0x...";
  },
};

const action = {
  type: "approveAgent",
  signatureChainId: "0x66eee" as const,
  hyperliquidChain: "Mainnet", // or "Testnet"
  agentAddress: "0x...",
  agentName: "Agent",
  nonce: Date.now(),
};

const signature = await signUserSignedAction({ wallet, action, types: ApproveAgentTypes });

await fetch("https://api.hyperliquid.xyz/exchange", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ action, signature, nonce: action.nonce }),
});
```

</details>

## Action hashing

`createL1ActionHash` is the keccak256 `connectionId` that `signL1Action` signs internally — `vaultAddress` and
`expiresAfter` feed into it exactly as they do when signing. Compute the hash yourself to verify that your action
serialization matches the SDK's:

```ts
import { createL1ActionHash } from "@bloxwap/hyperliquid/signing";

const hash = createL1ActionHash({
  action: { type: "cancel", cancels: [{ a: 0, o: 12345 }] },
  nonce: Date.now(),
});
```

> [!WARNING]
>
> The hash depends on key order in the action object. The expected order varies by action type — look it up in that
> action's valibot schema (e.g., `CancelRequest` for `cancel`), or hand the action to [`canonicalize`](#canonicalize).

## Canonicalize

`canonicalize` reorders an action's keys to match its valibot schema — the order an [L1 signature](#l1-action) commits
to. The signing functions don't reorder for you, so an action you build by hand must already be in schema order;
`canonicalize` guarantees it:

```ts
import { canonicalize } from "@bloxwap/hyperliquid/signing";
import { CancelRequest } from "@bloxwap/hyperliquid/api/exchange";

const action = canonicalize(CancelRequest.entries.action, {
  cancels: [{ o: 12345, a: 0 }],
  type: "cancel",
});
// → { type: "cancel", cancels: [{ a: 0, o: 12345 }] }

// `action` is now in schema order — pass it to `signL1Action` or `createL1ActionHash`
```

Each action's request schema is exported from `@bloxwap/hyperliquid/api/exchange` under the convention
`PascalCase(actionType) + "Request"` — `CancelRequest` for `cancel`, `OrderRequest` for `order`, and so on; pass its
`.entries.action`. It throws [`CanonicalizeError`](error-handling.md#canonicalizeerror) if the object has an unexpected
key or is missing a required one.

## Multi-sig actions

### signMultiSigL1

One call runs the whole L1 multi-sig flow: it collects an inner signature from every signer, wraps them, and signs the
wrapper with the leader (the first signer in the array).

It returns `{ action, signature }`, where `action` is the multi-sig wrapper — send that, not your original action.

Optional `isTestnet`, `vaultAddress`, and `expiresAfter` behave as in [`signL1Action`](#l1-actions).

<details>
<summary>viem</summary>

```ts
import { signMultiSigL1 } from "@bloxwap/hyperliquid/signing";
import { privateKeyToAccount } from "viem/accounts";

const multiSigUser = "0x..."; // the multi-sig account address
const signers = [
  privateKeyToAccount("0x..."), // leader — signs the wrapper
  privateKeyToAccount("0x..."),
] as const;

const action = { type: "scheduleCancel", time: Date.now() + 10_000 };
const nonce = Date.now();

const { action: multiSigAction, signature } = await signMultiSigL1({
  signers,
  multiSigUser,
  signatureChainId: "0x66eee",
  action,
  nonce,
});

await fetch("https://api.hyperliquid.xyz/exchange", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ action: multiSigAction, signature, nonce }),
});
```

</details>

<details>
<summary>Browser (viem)</summary>

```ts
import { signMultiSigL1 } from "@bloxwap/hyperliquid/signing";
import { createWalletClient, custom } from "viem";
import { arbitrum } from "viem/chains";

const [account] = (await window.ethereum!.request({ method: "eth_requestAccounts" })) as `0x${string}`[];
const leader = createWalletClient({
  account,
  chain: arbitrum,
  transport: custom(window.ethereum!),
});

const multiSigUser = "0x..."; // the multi-sig account address
const signers = [leader /* additional signers */] as const;

const action = { type: "scheduleCancel", time: Date.now() + 10_000 };
const nonce = Date.now();

const { action: multiSigAction, signature } = await signMultiSigL1({
  signers,
  multiSigUser,
  signatureChainId: "0x66eee",
  action,
  nonce,
});

await fetch("https://api.hyperliquid.xyz/exchange", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ action: multiSigAction, signature, nonce }),
});
```

</details>

<details>
<summary>Custom</summary>

```ts
import { signMultiSigL1 } from "@bloxwap/hyperliquid/signing";
import type { AbstractViemLocalAccount } from "@bloxwap/hyperliquid/signing";

const leader: AbstractViemLocalAccount = {
  address: "0x...",
  async signTypedData({ domain, types, primaryType, message }) {
    // Your EIP-712 signing logic (HSM, MPC, remote signer, etc.)
    return "0x...";
  },
};

const multiSigUser = "0x..."; // the multi-sig account address
const signers = [leader /* additional signers */] as const;

const action = { type: "scheduleCancel", time: Date.now() + 10_000 };
const nonce = Date.now();

const { action: multiSigAction, signature } = await signMultiSigL1({
  signers,
  multiSigUser,
  signatureChainId: "0x66eee",
  action,
  nonce,
});

await fetch("https://api.hyperliquid.xyz/exchange", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ action: multiSigAction, signature, nonce }),
});
```

</details>

### signMultiSigUserSigned

The user-signed counterpart: one call collects each signer's contribution, wraps it, and signs the wrapper with the
leader (the first signer). For the inner signatures it extends the action's `types` with the multi-sig fields, so you
pass the same `types` as the single-signer call.

It returns `{ action, signature }` — `action` is the wrapper to send, not your original action.

<details>
<summary>viem</summary>

```ts
import { signMultiSigUserSigned } from "@bloxwap/hyperliquid/signing";
import { UsdSendTypes } from "@bloxwap/hyperliquid/api/exchange";
import { privateKeyToAccount } from "viem/accounts";

const multiSigUser = "0x..."; // the multi-sig account address
const signers = [
  privateKeyToAccount("0x..."), // leader
  privateKeyToAccount("0x..."),
] as const;

const action = {
  type: "usdSend",
  signatureChainId: "0x66eee" as const,
  hyperliquidChain: "Mainnet" as const, // or "Testnet"
  destination: "0x...",
  amount: "100",
  time: Date.now(),
};

const { action: multiSigAction, signature } = await signMultiSigUserSigned({
  signers,
  multiSigUser,
  action,
  types: UsdSendTypes,
});

await fetch("https://api.hyperliquid.xyz/exchange", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ action: multiSigAction, signature, nonce: action.time }),
});
```

</details>

<details>
<summary>Browser (viem)</summary>

```ts
import { signMultiSigUserSigned } from "@bloxwap/hyperliquid/signing";
import { UsdSendTypes } from "@bloxwap/hyperliquid/api/exchange";
import { createWalletClient, custom } from "viem";
import { arbitrum } from "viem/chains";

const [account] = (await window.ethereum!.request({ method: "eth_requestAccounts" })) as `0x${string}`[];

const leader = createWalletClient({
  account,
  chain: arbitrum,
  transport: custom(window.ethereum!),
});

const multiSigUser = "0x..."; // the multi-sig account address
const signers = [leader /* additional signers */] as const;

const action = {
  type: "usdSend",
  signatureChainId: "0x66eee" as const,
  hyperliquidChain: "Mainnet" as const, // or "Testnet"
  destination: "0x...",
  amount: "100",
  time: Date.now(),
};

const { action: multiSigAction, signature } = await signMultiSigUserSigned({
  signers,
  multiSigUser,
  action,
  types: UsdSendTypes,
});

await fetch("https://api.hyperliquid.xyz/exchange", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ action: multiSigAction, signature, nonce: action.time }),
});
```

</details>

<details>
<summary>Custom</summary>

```ts
import { signMultiSigUserSigned } from "@bloxwap/hyperliquid/signing";
import { UsdSendTypes } from "@bloxwap/hyperliquid/api/exchange";
import type { AbstractViemLocalAccount } from "@bloxwap/hyperliquid/signing";

const leader: AbstractViemLocalAccount = {
  address: "0x...",
  async signTypedData({ domain, types, primaryType, message }) {
    return "0x...";
  },
};

const multiSigUser = "0x..."; // the multi-sig account address
const signers = [leader /* additional signers */] as const;

const action = {
  type: "usdSend",
  signatureChainId: "0x66eee" as const,
  hyperliquidChain: "Mainnet" as const, // or "Testnet"
  destination: "0x...",
  amount: "100",
  time: Date.now(),
};

const { action: multiSigAction, signature } = await signMultiSigUserSigned({
  signers,
  multiSigUser,
  action,
  types: UsdSendTypes,
});

await fetch("https://api.hyperliquid.xyz/exchange", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ action: multiSigAction, signature, nonce: action.time }),
});
```

</details>

## Wallet compatibility

All signing functions accept `AbstractWallet` — a union of supported wallet interfaces:

|                                                                                | `signTypedData`      | Address            | Chain ID       |
| ------------------------------------------------------------------------------ | -------------------- | ------------------ | -------------- |
| [viem Local Account](https://viem.sh/docs/accounts/local)                      | single params object | `address` property | fallback `0x1` |
| [viem JSON-RPC Account](https://viem.sh/docs/clients/wallet#json-rpc-accounts) | single params object | `getAddresses()`   | `getChainId()` |

Any object matching one of these interfaces works. Detection is by member presence only — declared parameter counts
are never inspected — so wrapped or adapted wallets qualify too, e.g. a hand-rolled adapter around an embedded-wallet
provider (Privy-style) declaring `signTypedData(...args)` or default parameters. For a custom signer (HSM, MPC, remote
service), implement the viem Local Account shape (`address` and `signTypedData`), as in the [Custom tab](#l1-actions).

Ethers-style wallets with positional `signTypedData(domain, types, value)` are **not** supported and are rejected with
an explicit error — wrap them in an adapter whose `signTypedData` takes a single viem-style params object
(`{ domain, types, primaryType, message }`).

## Private keys (WASM by default)

The simplest wallet is no wallet object at all: `ExchangeClient` accepts a raw 32-byte hex private key string as
`wallet`, and signs with it in-process:

```ts
import { ExchangeClient, HttpTransport } from "@bloxwap/hyperliquid";

const transport = new HttpTransport();
const client = new ExchangeClient({ transport, wallet: "0x..." }); // 0x + 64 hex chars

await client.order({
  orders: [
    /* ... */
  ],
  grouping: "na",
});
```

A key string signs with an embedded WebAssembly build of libsecp256k1 0.6.0 by default — no optional packages
required, and ~3× faster than `tiny-secp256k1` — the same primary backend
[`createFastLocalWallet`](#fast-local-wallet-wasm-secp256k1) uses, without the extra async call. The client starts
initializing the backend in the background when it is constructed: the embedded module is loaded dynamically (so
processes that never sign with a raw key do not parse it), compiled via `WebAssembly.instantiate`, blinded with fresh
randomness, validated for shape, and verified against a known-answer signature, public-key, and key-range self-check
before it is trusted with real keys. If the embedded build cannot run (for example where WebAssembly, SIMD, or
`wasm-unsafe-eval` CSP is unavailable, such as React Native), signing tries the optional
[`tiny-secp256k1`](https://github.com/bitcoinjs/tiny-secp256k1) package through an opaque dynamic import, and finally
falls back to pure-JS secp256k1 in `@noble/curves`, silently, because you never opted into WASM in the first place.
All backends are RFC 6979 deterministic with low-S normalization, so the signature is byte-identical either way (and to
viem's); the SDK's differential tests pin that identity across keys, networks, L1 actions and user-signed actions.

On an Apple M3 Max with Bun and a stubbed transport, switching from `tiny-secp256k1` to the embedded libsecp256k1 0.6.0
signer cut sequential `ExchangeClient.order()` SDK CPU time roughly in half (63 to 32 µs per order); compared against
viem's pure-JS `privateKeyToAccount` on Linux x64, WASM secp256k1 already cut per-order signing from ~274 µs to ~104 µs
on Node 24 and from ~155 µs to ~102 µs on Bun 1.4. The one-time backend initialization runs in the background from
construction, so call `await exchange.warmup()` at start-up if the very first order is latency-sensitive.

- **Where WASM loads.** The embedded libsecp256k1 0.6.0 module is base64-encoded inside the SDK (adding ~0.18 MB to the
  installed package) and instantiated from bytes, so it runs in Node, Bun, Deno, modern browsers, and Workers anywhere
  WebAssembly SIMD and `WebAssembly.instantiate` are allowed (in browsers with a strict CSP, that requires
  `wasm-unsafe-eval`). Where WebAssembly or SIMD is unavailable, the SDK falls back to optional `tiny-secp256k1`
  (loaded via an opaque dynamic import so bundlers never pull in its `.wasm` file), and then to pure-JS
  `@noble/curves`.
- **Opting out.** Pass a wallet object instead of the string: a viem account (`privateKeyToAccount(key)`) signs with
  viem's pure-JS noble as before, and `createFastLocalWallet(key, { wasm: false })` does the same through the SDK.
  Wallet objects are never upgraded: a viem account does not expose its key, so it keeps viem's signer.
- **Identity helpers.** `getWalletAddress`, `getWalletChainId` and `warmupSigning` also accept the key string, so
  `getWalletAddress(exchange.config.wallet)` keeps working whichever form you passed.
- **Typed-data fallback.** The SDK computes every built-in user-signed digest itself. Only an action its encoder cannot
  reproduce (for example a mixed-case checksummed address) is handed to `signTypedData`, which for a key string
  delegates to viem, imported lazily; that path needs `viem` installed.
- **Error surface.** A malformed key string throws `AbstractWalletError` synchronously from the `ExchangeClient`
  constructor (the key is never echoed into the message). A well-formed key outside the secp256k1 scalar range rejects
  on the first signing call.
- **Security note.** The key is held in-process for the life of the client, as with any local wallet; it is kept out
  of the carrier object's enumerable properties, so `JSON.stringify` and object spreads do not leak it.

## Fast local wallet (WASM secp256k1)

`createFastLocalWallet` builds a local account whose raw-digest signing runs on the SDK's embedded libsecp256k1 0.6.0
WASM signer (falling back to optional [`tiny-secp256k1`](https://github.com/bitcoinjs/tiny-secp256k1), then viem's
pure-JS secp256k1). All signers are RFC 6979 deterministic with low-S normalization, so the produced signature is
byte-identical to the viem one; the SDK's differential tests pin that identity.

```ts
import { createFastLocalWallet, signL1Action } from "@bloxwap/hyperliquid/signing";

const wallet = await createFastLocalWallet("0x..."); // same shape as a viem local account

const action = { type: "cancel", cancels: [{ a: 0, o: 12345 }] };
const signature = await signL1Action({ wallet, action, nonce: Date.now() });
```

How the fallback chain behaves:

- **Zero extra dependencies by default.** The embedded libsecp256k1 0.6.0 WASM module ships inside the SDK and loads
  dynamically on first use, so you do not need to install `tiny-secp256k1` in runtimes with WebAssembly SIMD and
  `WebAssembly.instantiate`. `tiny-secp256k1` remains an optional dependency (loaded through an opaque dynamic import
  that browser bundlers do not follow) as a non-SIMD WASM fallback; install it explicitly (`npm install tiny-secp256k1`)
  only if you run in a Node/Bun/Deno environment where the embedded SIMD module cannot instantiate.
- **Graceful fallback.** If neither WASM signer can initialize or pass the known-answer self-check (which checks
  signing, public-key derivation, and key-range validation once per process), the factory warns once and returns the
  plain viem account (noble path) — signing keeps working, just slower. Pass `{ wasm: false }` to skip the WASM path
  (and the warning) deliberately. A module that passes the check and later returns a short signature or a recovery id
  other than 0 or 1 is rejected instead of being sent.
- **`signTypedData` is not accelerated.** User-signed actions and multi-sig wrappers delegate to a viem local account
  created from the same key (imported lazily on first use), so those flows require `viem` installed. A wallet used only
  for L1 actions never loads viem.

Use it when signature latency is on the hot path — market making, high-frequency order management, bursts of cancels.
For occasional actions the default viem account is fine.

## WASM keccak

Every L1 action hashes its msgpack preimage with keccak256, and the EIP-712 `Agent` digest adds two more hashes per
signature. When the optional [`hash-wasm`](https://github.com/Daninet/hash-wasm) dependency is installed, those hashes
run on its WASM keccak instead of the pure-JS one in `@noble/hashes` — roughly 4-7× faster per hash (~0.5 µs vs ~2.2 µs
for a single-order preimage, ~8.5 µs vs ~61 µs for a 100-order one), which takes the SDK's non-ECDSA overhead per order
from ~11 µs down to ~5 µs.

The acceleration needs no code changes:

- **Automatic dispatch.** `ExchangeClient` starts loading the WASM module in the background when it is constructed (any
  other signing entry point starts it on its first hash); until it is ready — and permanently when `hash-wasm` is not
  installed — hashing transparently stays on `@noble/hashes`. `await preloadWasmKeccak()` (from
  `@bloxwap/hyperliquid/signing`) waits until the load has settled. Both compute keccak-256, so the
  output is byte-identical either way; the SDK's differential tests pin that identity across input sizes, block
  boundaries, and real action preimages.
- **Optional dependency.** `hash-wasm` is declared as an optional dependency and loaded through an opaque dynamic
  import, so a browser bundle does not have to resolve it. If your package manager skips optional dependencies, install
  it explicitly: `npm install hash-wasm`. A missing or broken module is never an error; the SDK just keeps the noble
  path.

Unlike `createFastLocalWallet`, the dispatch is ambient: every signing entry point benefits, including wallets you
already create today.

## Low-latency recipe (bots / HFT)

Stack the accelerators when signature and request latency are on the critical path:

1. **Batch orders.** Put many orders into one `exchange.order({ orders: [...] })` call: the whole batch is a single
   action with a single signature, which amortizes both the ECDSA cost and the request round trip. When orders arrive
   from independent call sites, [`createOrderBatcher`](clients.md#optional-order-batching) (from
   `@bloxwap/hyperliquid/actions/orderBatcher`) collects them into shared actions automatically.
2. **Pass the key directly.** `new ExchangeClient({ transport, wallet: "0x..." })` signs with WASM secp256k1 by
   default for every signature that remains (see [Private keys](#private-keys-wasm-by-default)).
   [`createFastLocalWallet`](#fast-local-wallet-wasm-secp256k1) is the equivalent wallet object, for the low-level
   signing functions. A viem `privateKeyToAccount` stays on pure-JS noble.
3. **`hash-wasm`.** Ambient keccak speedup on every L1 hash and Agent digest. Install the optional dep; no code change.
4. **`skipValidation: true`.** Skip the valibot parse and key canonicalization on trusted, already-canonical wire
   input (about 3× less non-ECDSA CPU). See [ExchangeClient](clients.md#skipping-validation-unsafe) for the contract.
5. **`await exchange.warmup()`.** Run it at start-up: the first order a cold process signs is several times slower than
   the steady state (measured ~5.5 ms vs ~0.1 ms with a viem local account). The WASM keccak is still loading, the
   curve's precomputed tables are not built, and nothing is compiled yet. `warmup()` settles all three (first order
   ~1.3 ms) without sending anything or consuming a nonce. It signs throwaway data only with keys held in the process
   (a raw private key string passed as `wallet`, viem `privateKeyToAccount` / `mnemonicToAccount` / `hdKeyToAccount`,
   `createFastLocalWallet`, or a `WalletClient` wrapping one), never with a JSON-RPC wallet or a custom HSM / MPC /
   remote signer. `warmupSigning(wallet)` from `@bloxwap/hyperliquid/signing` does the signing part without a client.

Measured (median of `bun run tests/perf/run.ts`, Bun 1.4.2 on a Linux x64 box with an Intel Xeon CPU; results vary by
machine):

- **Signing.** `signing/sign_l1_action_order_1`: ~159 µs per signed order with a viem local account, ~118 µs with
  `createFastLocalWallet`, about 26% less.
- **End to end.** `transaction/order_sequential` (one order per `order()` call, viem wallet, zero-latency mock
  transport): ~161 µs per order. `transaction/order_batch_100` (100 orders in one `order()` call): ~3.2 µs per order,
  about 50x less, because one action carries one signature for the whole batch.

```ts
import { ExchangeClient, HttpTransport } from "@bloxwap/hyperliquid";

// Install optional hash-wasm explicitly if your package manager skips optional deps: npm i hash-wasm
// A raw key string signs with embedded WASM libsecp256k1 by default; no wallet object or extra secp256k1 dep needed.
const exchange = new ExchangeClient({ transport: new HttpTransport(), wallet: "0x..." });
await exchange.warmup(); // settle the WASM modules and the JIT before the first latency-sensitive order

// One call carries one signature for the whole batch.
// The action must already be in canonical wire form when skipValidation is set.
await exchange.order(
  {
    orders: [
      { a: 0, b: true, p: "95000", s: "0.01", r: false, t: { limit: { tif: "Gtc" } } },
      { a: 0, b: true, p: "94900", s: "0.02", r: false, t: { limit: { tif: "Gtc" } } },
      { a: 0, b: false, p: "95100", s: "0.01", r: false, t: { limit: { tif: "Gtc" } } },
    ],
    grouping: "na",
  },
  { skipValidation: true },
);
```

Without `skipValidation: true` the other steps still apply and are safe for any input. Skipping validation is an
escape hatch: invalid input is no longer a client-side `ValidationError`; the server rejects it instead.

## Helpers

These functions work with any supported wallet type:

- `getWalletAddress` — returns the wallet address, always lowercase
- `getWalletChainId` — returns the wallet chain ID as hex, falls back to `"0x1"` for local wallets without a provider

```ts
import { getWalletAddress, getWalletChainId } from "@bloxwap/hyperliquid/signing";
import { privateKeyToAccount } from "viem/accounts";

const wallet = privateKeyToAccount("0x...");

const address = await getWalletAddress(wallet); // "0x..."
const chainId = await getWalletChainId(wallet); // "0xa4b1"
```
