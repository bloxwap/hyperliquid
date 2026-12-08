/**
 * Client for the Hyperliquid Exchange API endpoint.
 * @module
 */

import {
  outcomeDeploy,
  type OutcomeDeployParameters,
  type OutcomeDeploySuccessResponse,
  type OutcomeDeployOptions,
} from "./_methods/outcomeDeploy.ts";
import { HyperliquidError } from "../../_base.ts";
import {
  executeAction,
  signAction,
  submitAction,
  type CanonicalAction,
  type SignedAction,
  type ActionOptions,
} from "../../actions/execution.ts";
import { preloadWasmKeccak } from "../../signing/mod.ts";
import { preloadPrivateKeyWallet } from "../../signing/_privateKeyWallet.ts";
import { SymbolConverter } from "../../utils/mod.ts";
import type { ExchangeConfig, ExchangeSingleWalletConfig } from "./_methods/_base/mod.ts";
import { configWallet } from "./_methods/_base/_wallet.ts";

// ============================================================
// Methods Imports
// ============================================================

import {
  activateOutcomeDeployer,
  type ActivateOutcomeDeployerOptions,
  type ActivateOutcomeDeployerParameters,
  type ActivateOutcomeDeployerSuccessResponse,
} from "./_methods/activateOutcomeDeployer.ts";
import {
  agentEnableDexAbstraction,
  type AgentEnableDexAbstractionOptions,
  type AgentEnableDexAbstractionSuccessResponse,
} from "./_methods/agentEnableDexAbstraction.ts";
import {
  agentSendAsset,
  type AgentSendAssetOptions,
  type AgentSendAssetParameters,
  type AgentSendAssetSuccessResponse,
} from "./_methods/agentSendAsset.ts";
import {
  agentSetAbstraction,
  type AgentSetAbstractionOptions,
  type AgentSetAbstractionParameters,
  type AgentSetAbstractionSuccessResponse,
} from "./_methods/agentSetAbstraction.ts";
import {
  approveAgent,
  type ApproveAgentOptions,
  type ApproveAgentParameters,
  type ApproveAgentSuccessResponse,
} from "./_methods/approveAgent.ts";
import {
  approveBuilderFee,
  type ApproveBuilderFeeOptions,
  type ApproveBuilderFeeParameters,
  type ApproveBuilderFeeSuccessResponse,
} from "./_methods/approveBuilderFee.ts";
import {
  authorizeAqav2Role,
  type AuthorizeAqav2RoleOptions,
  type AuthorizeAqav2RoleParameters,
  type AuthorizeAqav2RoleSuccessResponse,
} from "./_methods/authorizeAqav2Role.ts";
import {
  batchModify,
  type BatchModifyOptions,
  type BatchModifyParameters,
  type BatchModifySuccessResponse,
} from "./_methods/batchModify.ts";
import {
  borrowLend,
  type BorrowLendOptions,
  type BorrowLendParameters,
  type BorrowLendSuccessResponse,
} from "./_methods/borrowLend.ts";
import { cancel, type CancelOptions, type CancelParameters, type CancelSuccessResponse } from "./_methods/cancel.ts";
import {
  cancelByCloid,
  type CancelByCloidOptions,
  type CancelByCloidParameters,
  type CancelByCloidSuccessResponse,
} from "./_methods/cancelByCloid.ts";
import {
  cDeposit,
  type CDepositOptions,
  type CDepositParameters,
  type CDepositSuccessResponse,
} from "./_methods/cDeposit.ts";
import {
  cDeposit2,
  type CDeposit2Options,
  type CDeposit2Parameters,
  type CDeposit2SuccessResponse,
} from "./_methods/cDeposit2.ts";
import { claimRewards, type ClaimRewardsOptions, type ClaimRewardsSuccessResponse } from "./_methods/claimRewards.ts";
import {
  convertToMultiSigUser,
  type ConvertToMultiSigUserOptions,
  type ConvertToMultiSigUserParameters,
  type ConvertToMultiSigUserSuccessResponse,
} from "./_methods/convertToMultiSigUser.ts";
import {
  createSubAccount,
  type CreateSubAccountOptions,
  type CreateSubAccountParameters,
  type CreateSubAccountSuccessResponse,
} from "./_methods/createSubAccount.ts";
import {
  createVault,
  type CreateVaultOptions,
  type CreateVaultParameters,
  type CreateVaultSuccessResponse,
} from "./_methods/createVault.ts";
import {
  cSignerAction,
  type CSignerActionOptions,
  type CSignerActionParameters,
  type CSignerActionSuccessResponse,
} from "./_methods/cSignerAction.ts";
import {
  cValidatorAction,
  type CValidatorActionOptions,
  type CValidatorActionParameters,
  type CValidatorActionSuccessResponse,
} from "./_methods/cValidatorAction.ts";
import {
  cWithdraw,
  type CWithdrawOptions,
  type CWithdrawParameters,
  type CWithdrawSuccessResponse,
} from "./_methods/cWithdraw.ts";
import {
  evmUserModify,
  type EvmUserModifyOptions,
  type EvmUserModifyParameters,
  type EvmUserModifySuccessResponse,
} from "./_methods/evmUserModify.ts";
import {
  finalizeEvmContract,
  type FinalizeEvmContractOptions,
  type FinalizeEvmContractParameters,
  type FinalizeEvmContractSuccessResponse,
} from "./_methods/finalizeEvmContract.ts";
import {
  gossipPriorityBid,
  type GossipPriorityBidOptions,
  type GossipPriorityBidParameters,
  type GossipPriorityBidSuccessResponse,
} from "./_methods/gossipPriorityBid.ts";
import {
  hip3LiquidatorTransfer,
  type Hip3LiquidatorTransferOptions,
  type Hip3LiquidatorTransferParameters,
  type Hip3LiquidatorTransferSuccessResponse,
} from "./_methods/hip3LiquidatorTransfer.ts";
import {
  linkStakingUser,
  type LinkStakingUserOptions,
  type LinkStakingUserParameters,
  type LinkStakingUserSuccessResponse,
} from "./_methods/linkStakingUser.ts";
import { modify, type ModifyOptions, type ModifyParameters, type ModifySuccessResponse } from "./_methods/modify.ts";
import { noop, type NoopOptions, type NoopParameters, type NoopSuccessResponse } from "./_methods/noop.ts";
import { order, type OrderOptions, type OrderParameters, type OrderSuccessResponse } from "./_methods/order.ts";
import {
  perpDeploy,
  type PerpDeployOptions,
  type PerpDeployParameters,
  type PerpDeploySuccessResponse,
} from "./_methods/perpDeploy.ts";
import { prepareRequest, type PreparedExchangeRequest } from "./_methods/prepareRequest.ts";
import {
  registerReferrer,
  type RegisterReferrerOptions,
  type RegisterReferrerParameters,
  type RegisterReferrerSuccessResponse,
} from "./_methods/registerReferrer.ts";
import {
  reserveRequestWeight,
  type ReserveRequestWeightOptions,
  type ReserveRequestWeightParameters,
  type ReserveRequestWeightSuccessResponse,
} from "./_methods/reserveRequestWeight.ts";
import {
  scheduleCancel,
  type ScheduleCancelOptions,
  type ScheduleCancelParameters,
  type ScheduleCancelSuccessResponse,
} from "./_methods/scheduleCancel.ts";
import {
  sendAsset,
  type SendAssetOptions,
  type SendAssetParameters,
  type SendAssetSuccessResponse,
} from "./_methods/sendAsset.ts";
import {
  sendToEvmWithData,
  type SendToEvmWithDataOptions,
  type SendToEvmWithDataParameters,
  type SendToEvmWithDataSuccessResponse,
} from "./_methods/sendToEvmWithData.ts";
import {
  setDisplayName,
  type SetDisplayNameOptions,
  type SetDisplayNameParameters,
  type SetDisplayNameSuccessResponse,
} from "./_methods/setDisplayName.ts";
import {
  setReferrer,
  type SetReferrerOptions,
  type SetReferrerParameters,
  type SetReferrerSuccessResponse,
} from "./_methods/setReferrer.ts";
import {
  spotDeploy,
  type SpotDeployOptions,
  type SpotDeployParameters,
  type SpotDeploySuccessResponse,
} from "./_methods/spotDeploy.ts";
import {
  spotSend,
  type SpotSendOptions,
  type SpotSendParameters,
  type SpotSendSuccessResponse,
} from "./_methods/spotSend.ts";
import {
  spotUser,
  type SpotUserOptions,
  type SpotUserParameters,
  type SpotUserSuccessResponse,
} from "./_methods/spotUser.ts";
import {
  stakingDeposit,
  type StakingDepositOptions,
  type StakingDepositParameters,
  type StakingDepositSuccessResponse,
} from "./_methods/stakingDeposit.ts";
import {
  stakingLinkDisableTradingUser,
  type StakingLinkDisableTradingUserOptions,
  type StakingLinkDisableTradingUserParameters,
  type StakingLinkDisableTradingUserSuccessResponse,
} from "./_methods/stakingLinkDisableTradingUser.ts";
import {
  stakingWithdraw,
  type StakingWithdrawOptions,
  type StakingWithdrawParameters,
  type StakingWithdrawSuccessResponse,
} from "./_methods/stakingWithdraw.ts";
import {
  subAccountModify,
  type SubAccountModifyOptions,
  type SubAccountModifyParameters,
  type SubAccountModifySuccessResponse,
} from "./_methods/subAccountModify.ts";
import {
  subAccountSpotTransfer,
  type SubAccountSpotTransferOptions,
  type SubAccountSpotTransferParameters,
  type SubAccountSpotTransferSuccessResponse,
} from "./_methods/subAccountSpotTransfer.ts";
import {
  subAccountTransfer,
  type SubAccountTransferOptions,
  type SubAccountTransferParameters,
  type SubAccountTransferSuccessResponse,
} from "./_methods/subAccountTransfer.ts";
import { submitPrepared, type SubmitPreparedOptions } from "./_methods/submitPrepared.ts";
import {
  tokenDelegate,
  type TokenDelegateOptions,
  type TokenDelegateParameters,
  type TokenDelegateSuccessResponse,
} from "./_methods/tokenDelegate.ts";
import {
  topUpIsolatedOnlyMargin,
  type TopUpIsolatedOnlyMarginOptions,
  type TopUpIsolatedOnlyMarginParameters,
  type TopUpIsolatedOnlyMarginSuccessResponse,
} from "./_methods/topUpIsolatedOnlyMargin.ts";
import {
  trailingStop,
  type TrailingStopOptions,
  type TrailingStopParameters,
  type TrailingStopSuccessResponse,
} from "./_methods/trailingStop.ts";
import {
  twapCancel,
  type TwapCancelOptions,
  type TwapCancelParameters,
  type TwapCancelSuccessResponse,
} from "./_methods/twapCancel.ts";
import {
  twapOrder,
  type TwapOrderOptions,
  type TwapOrderParameters,
  type TwapOrderSuccessResponse,
} from "./_methods/twapOrder.ts";
import {
  updateIsolatedMargin,
  type UpdateIsolatedMarginOptions,
  type UpdateIsolatedMarginParameters,
  type UpdateIsolatedMarginSuccessResponse,
} from "./_methods/updateIsolatedMargin.ts";
import {
  updateLeverage,
  type UpdateLeverageOptions,
  type UpdateLeverageParameters,
  type UpdateLeverageSuccessResponse,
} from "./_methods/updateLeverage.ts";
import {
  usdClassTransfer,
  type UsdClassTransferOptions,
  type UsdClassTransferParameters,
  type UsdClassTransferSuccessResponse,
} from "./_methods/usdClassTransfer.ts";
import {
  usdSend,
  type UsdSendOptions,
  type UsdSendParameters,
  type UsdSendSuccessResponse,
} from "./_methods/usdSend.ts";
import {
  userDexAbstraction,
  type UserDexAbstractionOptions,
  type UserDexAbstractionParameters,
  type UserDexAbstractionSuccessResponse,
} from "./_methods/userDexAbstraction.ts";
import {
  userOutcome,
  type UserOutcomeOptions,
  type UserOutcomeParameters,
  type UserOutcomeSuccessResponse,
} from "./_methods/userOutcome.ts";
import {
  userPortfolioMargin,
  type UserPortfolioMarginOptions,
  type UserPortfolioMarginParameters,
  type UserPortfolioMarginSuccessResponse,
} from "./_methods/userPortfolioMargin.ts";
import {
  userSetAbstraction,
  type UserSetAbstractionOptions,
  type UserSetAbstractionParameters,
  type UserSetAbstractionSuccessResponse,
} from "./_methods/userSetAbstraction.ts";
import {
  validatorAction,
  type ValidatorActionOptions,
  type ValidatorActionParameters,
  type ValidatorActionSuccessResponse,
} from "./_methods/validatorAction.ts";
import {
  validatorL1Stream,
  type ValidatorL1StreamOptions,
  type ValidatorL1StreamParameters,
  type ValidatorL1StreamSuccessResponse,
} from "./_methods/validatorL1Stream.ts";
import {
  validatorSignerAction,
  type ValidatorSignerActionOptions,
  type ValidatorSignerActionParameters,
  type ValidatorSignerActionSuccessResponse,
} from "./_methods/validatorSignerAction.ts";
import {
  vaultDistribute,
  type VaultDistributeOptions,
  type VaultDistributeParameters,
  type VaultDistributeSuccessResponse,
} from "./_methods/vaultDistribute.ts";
import {
  vaultModify,
  type VaultModifyOptions,
  type VaultModifyParameters,
  type VaultModifySuccessResponse,
} from "./_methods/vaultModify.ts";
import {
  vaultTransfer,
  type VaultTransferOptions,
  type VaultTransferParameters,
  type VaultTransferSuccessResponse,
} from "./_methods/vaultTransfer.ts";
import {
  withdraw,
  type WithdrawOptions,
  type WithdrawParameters,
  type WithdrawSuccessResponse,
} from "./_methods/withdraw.ts";
import {
  withdraw3,
  type Withdraw3Options,
  type Withdraw3Parameters,
  type Withdraw3SuccessResponse,
} from "./_methods/withdraw3.ts";
import { warmup } from "./_methods/warmup.ts";

// ============================================================
// Symbol-based Asset References
// ============================================================

/**
 * Coin symbol alternative to a raw asset-ID field, resolved via the client's symbol converter
 * before dispatch (see the `symbolConverter` config option).
 */
export interface CoinAssetRef {
  /**
   * Coin symbol resolved to the asset ID before dispatch: perp name (`"BTC"`), spot pair
   * (`"HYPE/USDC"`), builder-dex asset (`"dex:ASSET"`, requires the converter's `dexs` option),
   * or outcome-market slug. When both the raw asset ID and `coin` are set, `coin` wins.
   */
  coin?: string;
}

/**
 * Adds an optional {@linkcode CoinAssetRef | coin} symbol alternative to the asset-ID field `K`
 * of `T`, which becomes optional. Resolution is an `ExchangeClient` convenience — the raw
 * functions in `@bloxwap/hyperliquid/api/exchange` take asset IDs only.
 */
export type CoinResolvable<T, K extends keyof T> = Omit<T, K> & Partial<Pick<T, K>> & CoinAssetRef;

/** {@linkcode OrderParameters} where each order may use a `coin` symbol instead of the raw asset ID `a`. */
export type CoinOrderParameters = Omit<OrderParameters, "orders"> & {
  /** Array of order parameters. */
  orders: CoinResolvable<OrderParameters["orders"][number], "a">[];
};

/** {@linkcode ModifyParameters} where the order may use a `coin` symbol instead of the raw asset ID `a`. */
export type CoinModifyParameters = Omit<ModifyParameters, "order"> & {
  /** Order parameters. */
  order: CoinResolvable<ModifyParameters["order"], "a">;
};

/** {@linkcode BatchModifyParameters} where each order may use a `coin` symbol instead of the raw asset ID `a`. */
export type CoinBatchModifyParameters = Omit<BatchModifyParameters, "modifies"> & {
  /** Order modifications. */
  modifies: (Omit<BatchModifyParameters["modifies"][number], "order"> & {
    /** Order parameters. */
    order: CoinResolvable<BatchModifyParameters["modifies"][number]["order"], "a">;
  })[];
};

/** {@linkcode CancelParameters} where each cancel may use a `coin` symbol instead of the raw asset ID `a`. */
export type CoinCancelParameters = Omit<CancelParameters, "cancels"> & {
  /** Orders to cancel by asset and order ID. */
  cancels: CoinResolvable<CancelParameters["cancels"][number], "a">[];
};

/** {@linkcode CancelByCloidParameters} where each cancel may use a `coin` symbol instead of the raw asset ID `asset`. */
export type CoinCancelByCloidParameters = Omit<CancelByCloidParameters, "cancels"> & {
  /** Orders to cancel by asset and client order ID. */
  cancels: CoinResolvable<CancelByCloidParameters["cancels"][number], "asset">[];
};

/** {@linkcode TwapOrderParameters} where the TWAP may use a `coin` symbol instead of the raw asset ID `a`. */
export type CoinTwapOrderParameters = Omit<TwapOrderParameters, "twap"> & {
  /** Twap parameters. */
  twap: CoinResolvable<TwapOrderParameters["twap"], "a">;
};

/** {@linkcode TwapCancelParameters} with a `coin` symbol alternative to the raw asset ID `a`. */
export type CoinTwapCancelParameters = CoinResolvable<TwapCancelParameters, "a">;

/** {@linkcode UpdateLeverageParameters} with a `coin` symbol alternative to the raw asset ID `asset`. */
export type CoinUpdateLeverageParameters = CoinResolvable<UpdateLeverageParameters, "asset">;

/** {@linkcode UpdateIsolatedMarginParameters} with a `coin` symbol alternative to the raw asset ID `asset`. */
export type CoinUpdateIsolatedMarginParameters = CoinResolvable<UpdateIsolatedMarginParameters, "asset">;

/** {@linkcode TopUpIsolatedOnlyMarginParameters} with a `coin` symbol alternative to the raw asset ID `asset`. */
export type CoinTopUpIsolatedOnlyMarginParameters = CoinResolvable<TopUpIsolatedOnlyMarginParameters, "asset">;

/** {@linkcode TrailingStopParameters} with a `coin` symbol alternative to the raw asset ID `asset`. */
export type CoinTrailingStopParameters = CoinResolvable<TrailingStopParameters, "asset">;

// ============================================================
// Symbol Resolution
// ============================================================

/** Lazily created symbol converters per config (keyed by object identity). */
const lazySymbolConverters = new WeakMap<ExchangeConfig, Promise<SymbolConverter>>();

/**
 * Returns the configured symbol converter, lazily creating and loading one over the config's
 * transport when the config does not provide one.
 */
function getSymbolConverter(config: ExchangeConfig): Promise<SymbolConverter> {
  if (config.symbolConverter) return Promise.resolve(config.symbolConverter);
  let promise = lazySymbolConverters.get(config);
  if (promise === undefined) {
    promise = SymbolConverter.create({ transport: config.transport });
    lazySymbolConverters.set(config, promise);
  }
  return promise;
}

function hasAnyCoin(entries: readonly ({ coin?: string } | null | undefined)[]): boolean {
  for (let i = 0; i < entries.length; i++) {
    if (entries[i]?.coin !== undefined) return true;
  }
  return false;
}

function hasAnyModifyCoin(entries: readonly ({ order?: { coin?: string } } | null | undefined)[]): boolean {
  for (let i = 0; i < entries.length; i++) {
    if (entries[i]?.order?.coin !== undefined) return true;
  }
  return false;
}

/**
 * Resolves `coin` symbols on `entries` to raw asset IDs written into `assetKey`. Entries without
 * `coin` pass through unchanged (same object reference); entries with `coin` are copied with
 * `coin` removed and the resolved asset ID placed first, preserving canonical wire key order.
 *
 * @throws {HyperliquidError} When a `coin` symbol is unknown to the converter.
 */
async function resolveCoinRefs<E extends { coin?: string }>(
  config: ExchangeConfig,
  entries: readonly E[],
  assetKey: "a" | "asset",
): Promise<E[]> {
  if (!hasAnyCoin(entries)) return [...entries];
  const converter = await getSymbolConverter(config);
  const out = new Array<E>(entries.length);
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i];
    const coin = entry.coin;
    if (coin === undefined) {
      out[i] = entry;
      continue;
    }
    const assetId = converter.getAssetId(coin);
    if (assetId === undefined) {
      throw new HyperliquidError(
        `Unknown coin: "${coin}". Expected a perp name ("BTC"), spot pair ("HYPE/USDC"), ` +
          'builder-dex asset ("dex:ASSET"), or outcome-market slug — or pass the raw asset ID instead.',
      );
    }
    const rebuilt: Record<string, unknown> = { [assetKey]: assetId };
    for (const key in entry) {
      if (Object.hasOwn(entry, key) && key !== "coin" && key !== assetKey) {
        rebuilt[key] = (entry as Record<string, unknown>)[key];
      }
    }
    out[i] = rebuilt as E;
  }
  return out;
}

// ============================================================
// Client
// ============================================================

/**
 * Execute actions: place orders, cancel orders, transfer funds, etc.
 *
 * Corresponds to the {@link https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint | Exchange endpoint}.
 *
 * Nonces come from one realm-wide manager per signer address and network, shared by every
 * `ExchangeClient` and every loaded copy of the SDK in this process. Another OS process or worker
 * thread does not share that map: give it a different API wallet, or pass one coordinated
 * `nonceManager` on `config`. A custom manager must return millisecond timestamps inside the
 * exchange's `(now - 2 days, now + 1 day)` window.
 */
export class ExchangeClient<C extends ExchangeConfig = ExchangeSingleWalletConfig> {
  readonly config: C;

  /**
   * Creates an instance of the ExchangeClient.
   *
   * @param config Configuration for Exchange API requests. See {@link ExchangeConfig}.
   *
   * @example Local key — fastest
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   *
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   *
   * const client = new hl.ExchangeClient({ transport, wallet: "0x..." }); // raw 32-byte private key
   * ```
   *
   * secp256k1 is ~90% of the cost of signing an order, so which curve implementation the wallet
   * uses dominates every write path. A raw private key string signs with the WASM secp256k1 of the
   * optional `tiny-secp256k1` dependency by default, falling back to pure-JS `@noble/curves` when
   * the WASM module cannot load (e.g. in a bundled browser app); the signature is byte-identical
   * either way. Measured on an Intel Xeon box with a zero-latency mock transport: ~104 µs per
   * `order()` against ~274 µs for a viem local account on Node 24, ~102 µs against ~155 µs on
   * Bun 1.4. To opt out, pass a viem account (`privateKeyToAccount(key)`) or
   * `createFastLocalWallet(key, { wasm: false })` as the wallet instead.
   *
   * Wallet objects are never upgraded: a viem local account does not expose the key material, so
   * it keeps signing on viem's pure-JS secp256k1.
   *
   * @example [viem](https://viem.sh/docs/clients/wallet#local-accounts-private-key-mnemonic-etc)
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   *
   * const client = new hl.ExchangeClient({ transport, wallet });
   * ```
   *
   * @example Multi-sig
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const signer1 = privateKeyToAccount("0x...");
   * const signer2 = privateKeyToAccount("0x...");
   * // ... and more signers
   *
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   *
   * const client = new hl.ExchangeClient({
   *   transport,
   *   signers: [signer1, signer2],
   *   multiSigUser: "0x...",
   * });
   * ```
   */
  constructor(config: C) {
    this.config = config;
    // Start loading the optional WASM keccak now rather than on the first hash, so it is usually
    // ready before the first action is signed. Never rejects; see `preloadWasmKeccak`.
    void preloadWasmKeccak();
    // A raw private key gets the same treatment for its signing backend: kick the one-time WASM
    // load + self-check now so the first order does not pay it. The preload rejects only for a
    // well-formed key outside the secp256k1 scalar range; that must surface on the first signing
    // call (the memoized init re-rejects there), so the background rejection is swallowed here.
    // A malformed string instead throws synchronously from `configWallet`, by contract.
    if ("wallet" in config && typeof config.wallet === "string") {
      void preloadPrivateKeyWallet(configWallet(config as ExchangeSingleWalletConfig)).catch(() => {});
    }
  }

  /**
   * Allocate a nonce and sign a validated action without posting it.
   * @param action Action produced by an SDK builder.
   * @param options Signing options and cancellation signal.
   * @return An immutable signed request with the action's response type.
   * @throws {HyperliquidError} When action ownership or dispatch policy is invalid.
   */
  sign<T>(action: CanonicalAction<T>, options?: ActionOptions): Promise<SignedAction<T>> {
    return signAction(this.config, action, options);
  }

  /**
   * Submit an owned signed action without signing again.
   * @param signed Signed request produced by signAction.
   * @param options Cancellation signal for submission.
   * @return The action's response.
   * @throws {HyperliquidError} When request ownership, network, or dispatch policy is invalid.
   */
  submit<T>(signed: SignedAction<T>, options?: { signal?: AbortSignal }): Promise<T> {
    return submitAction(this.config, signed, options);
  }

  /**
   * Execute a reusable validated action through the coordinated signing path.
   * @param action Action produced by an SDK builder.
   * @param options Signing options and cancellation signal.
   * @return The action's response.
   * @throws {HyperliquidError} When action ownership or dispatch policy is invalid.
   */
  execute<T>(action: CanonicalAction<T>, options?: ActionOptions): Promise<T> {
    return executeAction(this.config, action, options);
  }

  /**
   * Warm the signing path so the first action signs at steady-state speed.
   *
   * A cold process signs its first order several times slower than later ones (measured ~5 ms vs
   * ~0.1 ms): the optional WASM keccak is still loading, the curve's precomputed tables are not
   * built yet, and none of the validation or signing code is compiled. Call this during start-up,
   * before the first latency-sensitive action.
   *
   * Signs throwaway data only with wallets whose key is held in this process (a raw private key
   * string passed as `wallet`, viem `privateKeyToAccount` / `mnemonicToAccount` /
   * `hdKeyToAccount`, `createFastLocalWallet`, or a viem `WalletClient` wrapping one). JSON-RPC
   * wallets and custom signers (HSM, MPC, remote services) are never asked to sign; they get the
   * hash-path warm-up only. Nothing is sent and no nonce is consumed.
   *
   * @return A promise that resolves when the warm-up has finished.
   *
   * @throws {AbstractWalletError} When an in-process wallet fails to sign.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.warmup();
   * ```
   */
  warmup(): Promise<void> {
    return warmup(this.config);
  }

  /**
   * Activate or deactivate the signer as an outcome deployer.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.activateOutcomeDeployer({ activate: { venueName: "ab" } });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/hip-4-deployer-actions#activation
   */
  activateOutcomeDeployer(
    params: ActivateOutcomeDeployerParameters,
    opts?: ActivateOutcomeDeployerOptions,
  ): Promise<ActivateOutcomeDeployerSuccessResponse> {
    return activateOutcomeDeployer(this.config, params, opts);
  }

  /**
   * Enable HIP-3 DEX abstraction.
   *
   * Signing: L1 Action.
   *
   * @deprecated use {@linkcode agentSetAbstraction} instead — will be removed in v1.0.
   *
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.agentEnableDexAbstraction();
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#enable-hip-3-dex-abstraction-agent
   */
  agentEnableDexAbstraction(
    opts?: AgentEnableDexAbstractionOptions,
  ): Promise<AgentEnableDexAbstractionSuccessResponse> {
    return agentEnableDexAbstraction(this.config, opts);
  }

  /**
   * Transfer tokens on behalf of the principal via an agent wallet.
   *
   * Like {@link sendAsset} but signed as an L1 action by the agent wallet (instead of EIP-712 by the principal).
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const agentWallet = privateKeyToAccount("0x..."); // approved agent's private key
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet: agentWallet });
   *
   * await client.agentSendAsset({
   *   destination: "0x0000000000000000000000000000000000000001",
   *   sourceDex: "",
   *   destinationDex: "test",
   *   token: "USDC:0xeb62eee3685fc4c43992febcd9e75443",
   *   amount: "1",
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#agent-send-asset
   */
  agentSendAsset(
    params: AgentSendAssetParameters,
    opts?: AgentSendAssetOptions,
  ): Promise<AgentSendAssetSuccessResponse> {
    return agentSendAsset(this.config, params, opts);
  }

  /**
   * Set user abstraction mode (method for agent wallet).
   *
   * Like {@link userSetAbstraction} but signed as an L1 action by the agent wallet (instead of EIP-712 by the principal).
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.agentSetAbstraction({ abstraction: "u" });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#set-user-abstraction-agent
   */
  agentSetAbstraction(
    params: AgentSetAbstractionParameters,
    opts?: AgentSetAbstractionOptions,
  ): Promise<AgentSetAbstractionSuccessResponse> {
    return agentSetAbstraction(this.config, params, opts);
  }

  /**
   * Approve an agent to sign on behalf of the master account.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example Basic usage
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.approveAgent({ agentAddress: "0x...", agentName: "myAgent" });
   * ```
   * @example With expiration timestamp
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * const expirationTimestamp = Date.now() + 24 * 60 * 60 * 1000;
   * await client.approveAgent({
   *   agentAddress: "0x...",
   *   agentName: `myAgent valid_until ${expirationTimestamp}`,
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#approve-an-api-wallet
   */
  approveAgent(params: ApproveAgentParameters, opts?: ApproveAgentOptions): Promise<ApproveAgentSuccessResponse> {
    return approveAgent(this.config, params, opts);
  }

  /**
   * Approve a maximum fee rate for a builder.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.approveBuilderFee({ maxFeeRate: "0.01%", builder: "0x..." });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#approve-a-builder-fee
   */
  approveBuilderFee(
    params: ApproveBuilderFeeParameters,
    opts?: ApproveBuilderFeeOptions,
  ): Promise<ApproveBuilderFeeSuccessResponse> {
    return approveBuilderFee(this.config, params, opts);
  }

  /**
   * Authorize an AQAv2 role.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.authorizeAqav2Role({
   *   token: 0,
   *   role: "technical",
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#authorize-aqav2-role
   */
  authorizeAqav2Role(
    params: AuthorizeAqav2RoleParameters,
    opts?: AuthorizeAqav2RoleOptions,
  ): Promise<AuthorizeAqav2RoleSuccessResponse> {
    return authorizeAqav2Role(this.config, params, opts);
  }

  /**
   * Modify multiple orders.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful variant of {@link OrderResponse} without error statuses.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * const data = await client.batchModify({
   *   modifies: [
   *     {
   *       oid: 123,
   *       order: {
   *         a: 0,
   *         b: true,
   *         p: "31000",
   *         s: "0.2",
   *         r: false,
   *         t: { limit: { tif: "Gtc" } },
   *       },
   *     },
   *   ],
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#modify-multiple-orders
   */
  batchModify(params: CoinBatchModifyParameters, opts?: BatchModifyOptions): Promise<BatchModifySuccessResponse> {
    if (!Array.isArray(params.modifies) || !hasAnyModifyCoin(params.modifies)) {
      return batchModify(this.config, params as BatchModifyParameters, opts);
    }
    return resolveCoinRefs(
      this.config,
      params.modifies.map((m) => m.order),
      "a",
    ).then((orders) =>
      batchModify(
        this.config,
        {
          ...params,
          modifies: params.modifies.map((m, i) => ({ ...m, order: orders[i] })),
        } as BatchModifyParameters,
        opts,
      ),
    );
  }

  /**
   * Borrow or lend assets.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.borrowLend({ operation: "supply", token: 0, amount: "20" });
   * ```
   */
  borrowLend(params: BorrowLendParameters, opts?: BorrowLendOptions): Promise<BorrowLendSuccessResponse> {
    return borrowLend(this.config, params, opts);
  }

  /**
   * Cancel order(s).
   *
   * Signing: L1 Action.
   *
   * Rate limit: this batched action costs `1 + floor(cancels.length / 40)` weight of the shared
   * per-IP REST budget (1200 weight/minute) — a batch of 40+ cancels costs 2 weight, 80+ costs 3.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful variant of {@link CancelResponse} without error statuses.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.cancel({ cancels: [{ a: 0, o: 123 }] });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#cancel-order-s
   */
  cancel(params: CoinCancelParameters, opts?: CancelOptions): Promise<CancelSuccessResponse> {
    if (!Array.isArray(params.cancels) || !hasAnyCoin(params.cancels)) {
      return cancel(this.config, params as CancelParameters, opts);
    }
    return resolveCoinRefs(this.config, params.cancels, "a").then((cancels) =>
      cancel(this.config, { ...params, cancels } as CancelParameters, opts),
    );
  }

  /**
   * Cancel order(s) by cloid.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful variant of {@link CancelResponse} without error statuses.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.cancelByCloid({
   *   cancels: [
   *     { asset: 0, cloid: "0x..." },
   *   ],
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#cancel-order-s-by-cloid
   */
  cancelByCloid(
    params: CoinCancelByCloidParameters,
    opts?: CancelByCloidOptions,
  ): Promise<CancelByCloidSuccessResponse> {
    if (!Array.isArray(params.cancels) || !hasAnyCoin(params.cancels)) {
      return cancelByCloid(this.config, params as CancelByCloidParameters, opts);
    }
    return resolveCoinRefs(this.config, params.cancels, "asset").then((cancels) =>
      cancelByCloid(this.config, { ...params, cancels } as CancelByCloidParameters, opts),
    );
  }

  /**
   * Transfer native token from the user spot account into staking for delegating to validators.
   *
   * Signing: User-Signed EIP-712.
   *
   * @deprecated use {@linkcode stakingDeposit} instead — will be removed in v1.0.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.cDeposit({ wei: 1 * 1e8 });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#deposit-into-staking
   */
  cDeposit(params: CDepositParameters, opts?: CDepositOptions): Promise<CDepositSuccessResponse> {
    return cDeposit(this.config, params, opts);
  }

  /**
   * Transfer native token from the user spot account into staking (method for agent wallet).
   *
   * Like {@link cDeposit} but signed as an L1 action by the agent wallet (instead of EIP-712 by the principal).
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.cDeposit2({
   *   wei: 1 * 1e8,
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#deposit-into-staking-agent
   */
  cDeposit2(params: CDeposit2Parameters, opts?: CDeposit2Options): Promise<CDeposit2SuccessResponse> {
    return cDeposit2(this.config, params, opts);
  }

  /**
   * Claim rewards from referral program.
   *
   * Signing: L1 Action.
   *
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.claimRewards();
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#claim-rewards
   */
  claimRewards(opts?: ClaimRewardsOptions): Promise<ClaimRewardsSuccessResponse> {
    return claimRewards(this.config, opts);
  }

  /**
   * Convert a single-signature account to a multi-signature account or vice versa.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example Convert to multi-sig
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.convertToMultiSigUser({
   *   signers: {
   *     authorizedUsers: ["0x...", "0x...", "0x..."],
   *     threshold: 2,
   *   },
   * });
   * ```
   *
   * @example Convert to single-sig
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.convertToMultiSigUser({ signers: null });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/hypercore/multi-sig
   */
  convertToMultiSigUser(
    params: ConvertToMultiSigUserParameters,
    opts?: ConvertToMultiSigUserOptions,
  ): Promise<ConvertToMultiSigUserSuccessResponse> {
    return convertToMultiSigUser(this.config, params, opts);
  }

  /**
   * Create a sub-account.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Response for creating a sub-account.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * const data = await client.createSubAccount({ name: "..." });
   * ```
   */
  createSubAccount(
    params: CreateSubAccountParameters,
    opts?: CreateSubAccountOptions,
  ): Promise<CreateSubAccountSuccessResponse> {
    return createSubAccount(this.config, params, opts);
  }

  /**
   * Create a vault.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Response for creating a vault.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * const data = await client.createVault({
   *   name: "...",
   *   description: "...",
   *   initialUsd: 100 * 1e6,
   * });
   * ```
   */
  createVault(params: CreateVaultParameters, opts?: CreateVaultOptions): Promise<CreateVaultSuccessResponse> {
    return createVault(this.config, params, opts);
  }

  /**
   * Jail or unjail self as a validator signer.
   *
   * Signing: L1 Action.
   *
   * @deprecated use {@linkcode validatorSignerAction} instead — will be removed in v1.0.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example Jail self
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.cSignerAction({ jailSelf: null });
   * ```
   *
   * @example Unjail self
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.cSignerAction({ unjailSelf: null });
   * ```
   */
  cSignerAction(params: CSignerActionParameters, opts?: CSignerActionOptions): Promise<CSignerActionSuccessResponse> {
    return cSignerAction(this.config, params, opts);
  }

  /**
   * Action related to validator management.
   *
   * Signing: L1 Action.
   *
   * @deprecated use {@linkcode validatorAction} instead — will be removed in v1.0.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.cValidatorAction({
   *   changeProfile: {
   *     node_ip: { Ip: "1.2.3.4" },
   *     name: "...",
   *     description: "...",
   *     unjailed: true,
   *     disable_delegations: false,
   *     commission_bps: null,
   *     signer: null,
   *   },
   * });
   * ```
   */
  cValidatorAction(
    params: CValidatorActionParameters,
    opts?: CValidatorActionOptions,
  ): Promise<CValidatorActionSuccessResponse> {
    return cValidatorAction(this.config, params, opts);
  }

  /**
   * Transfer native token from staking into the user's spot account.
   *
   * Signing: User-Signed EIP-712.
   *
   * @deprecated use {@linkcode stakingWithdraw} instead — will be removed in v1.0.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.cWithdraw({ wei: 1 * 1e8 });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#withdraw-from-staking
   */
  cWithdraw(params: CWithdrawParameters, opts?: CWithdrawOptions): Promise<CWithdrawSuccessResponse> {
    return cWithdraw(this.config, params, opts);
  }

  /**
   * Configure block type for EVM transactions.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.evmUserModify({ usingBigBlocks: true });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/hyperevm/dual-block-architecture
   */
  evmUserModify(params: EvmUserModifyParameters, opts?: EvmUserModifyOptions): Promise<EvmUserModifySuccessResponse> {
    return evmUserModify(this.config, params, opts);
  }

  /**
   * Finalize the link between a HyperCore spot token and an ERC-20 contract on the HyperEVM.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example Finalize from an EOA-deployed contract
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.finalizeEvmContract({ token: 200, input: { create: { nonce: 0 } } });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/hyperevm/hypercore-less-than-greater-than-hyperevm-transfers
   */
  finalizeEvmContract(
    params: FinalizeEvmContractParameters,
    opts?: FinalizeEvmContractOptions,
  ): Promise<FinalizeEvmContractSuccessResponse> {
    return finalizeEvmContract(this.config, params, opts);
  }

  /**
   * Bid in a gossip priority Dutch auction to receive prioritized mempool data for an IP.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.gossipPriorityBid({
   *   slotId: 0,
   *   ip: "1.2.3.4",
   *   maxGas: 100_000_000, // 1 HYPE
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/priority-fees
   */
  gossipPriorityBid(
    params: GossipPriorityBidParameters,
    opts?: GossipPriorityBidOptions,
  ): Promise<GossipPriorityBidSuccessResponse> {
    return gossipPriorityBid(this.config, params, opts);
  }

  /**
   * Deposit into or withdraw from the HIP-3 DEX backstop liquidator.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.hip3LiquidatorTransfer({
   *   dex: "test",
   *   ntl: 1_000_000_000, // 1000 quote tokens (1e-6 units)
   *   isDeposit: true,
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#deposit-or-withdraw-from-an-hip-3-dexs-backstop-liquidator
   */
  hip3LiquidatorTransfer(
    params: Hip3LiquidatorTransferParameters,
    opts?: Hip3LiquidatorTransferOptions,
  ): Promise<Hip3LiquidatorTransferSuccessResponse> {
    return hip3LiquidatorTransfer(this.config, params, opts);
  }

  /**
   * Link staking and trading accounts for fee discount attribution.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.linkStakingUser({ user: "0x...", isFinalize: false });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/trading/fees#staking-linking
   */
  linkStakingUser(
    params: LinkStakingUserParameters,
    opts?: LinkStakingUserOptions,
  ): Promise<LinkStakingUserSuccessResponse> {
    return linkStakingUser(this.config, params, opts);
  }

  /**
   * Modify an order.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.modify({
   *   oid: 123,
   *   order: {
   *     a: 0,
   *     b: true,
   *     p: "31000",
   *     s: "0.2",
   *     r: false,
   *     t: { limit: { tif: "Gtc" } },
   *   },
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#modify-an-order
   */
  modify(params: CoinModifyParameters, opts?: ModifyOptions): Promise<ModifySuccessResponse> {
    if (params.order?.coin === undefined) {
      return modify(this.config, params as ModifyParameters, opts);
    }
    return resolveCoinRefs(this.config, [params.order], "a").then(([resolvedOrder]) =>
      modify(this.config, { ...params, order: resolvedOrder } as ModifyParameters, opts),
    );
  }

  /**
   * Place an order(s).
   *
   * Signing: L1 Action.
   *
   * Rate limit: this batched action costs `1 + floor(orders.length / 40)` weight of the shared
   * per-IP REST budget (1200 weight/minute) — a batch of 40+ orders costs 2 weight, 80+ costs 3.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful variant of {@link OrderResponse} without error statuses.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * const data = await client.order({
   *   orders: [
   *     {
   *       a: 0,
   *       b: true,
   *       p: "30000",
   *       s: "0.1",
   *       r: false,
   *       t: { limit: { tif: "Gtc" } },
   *     },
   *   ],
   *   grouping: "na",
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#place-an-order
   */
  order(params: CoinOrderParameters, opts?: OrderOptions): Promise<OrderSuccessResponse> {
    if (!Array.isArray(params.orders) || !hasAnyCoin(params.orders)) {
      return order(this.config, params as OrderParameters, opts);
    }
    return resolveCoinRefs(this.config, params.orders, "a").then((orders) =>
      order(this.config, { ...params, orders } as OrderParameters, opts),
    );
  }

  /**
   * This action does not do anything (no operation), but causes the nonce to be marked as used.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.noop({ nonce: 1730000000000 });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#invalidate-pending-nonce-noop
   */
  noop(params: NoopParameters, opts?: NoopOptions): Promise<NoopSuccessResponse> {
    return noop(this.config, params, opts);
  }

  /**
   * Deploying HIP-3 assets.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.perpDeploy({
   *   registerAsset: {
   *     maxGas: 1000000,
   *     assetRequest: {
   *       coin: "USDC",
   *       szDecimals: 8,
   *       oraclePx: "1",
   *       marginTableId: 1,
   *       onlyIsolated: false,
   *     },
   *     dex: "test",
   *     schema: null,
   *   },
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/hip-3-deployer-actions
   */
  perpDeploy(params: PerpDeployParameters, opts?: PerpDeployOptions): Promise<PerpDeploySuccessResponse> {
    return perpDeploy(this.config, params, opts);
  }

  /**
   * Build a fully signed Exchange request without sending it (sign now, submit later).
   *
   * Runs `run` against a capture transport: the callback executes any Exchange method exactly as
   * usual (validation, nonce issuance, signing), but the resulting request is captured instead of
   * being posted. The returned payload can be submitted later with {@linkcode submitPrepared} —
   * useful for latency-critical flows (e.g. a pre-signed cancel-all fired with zero signing latency).
   *
   * The nonce is consumed at prepare time: it is fresh and monotonic when the payload is signed.
   * **A prepared payload stays valid while its nonce is among the 100 highest the exchange has seen
   * from the wallet** (and within the block-timestamp window) — another request consuming a later
   * nonce does NOT invalidate it; it goes stale only after 100 newer nonces have been consumed.
   * Prepare immediately before use anyway: the fewer intervening requests, the longer the payload
   * stays submittable.
   *
   * The callback must issue exactly one request (one Exchange method call) to the `exchange`
   * endpoint. Exactly-one is enforced — synchronously recorded, fail-closed at finalize — for
   * every attempt that reaches the capture transport before the callback's returned promise
   * settles: any invalid attempt arriving within that window — a request to a non-`exchange`
   * endpoint or a second request — fails the whole `prepareRequest` call, even if the callback
   * swallowed the rejection.
   *
   * The callback contract is the exported Exchange methods (e.g. `order`, `cancel`). Direct
   * `transport.request("exchange", ...)` calls are supported only with well-formed signed
   * payloads (`{ action, signature, nonce }`) and are validated defensively: malformed payloads —
   * including ones whose getters or Proxy traps throw — are recorded as invalid attempts and
   * rejected with a contract error, and a valid direct payload is copied before any mutation
   * (frozen objects are safe).
   *
   * Limitations (beyond callback settle, enforcement is best-effort):
   * - An attempt that reaches the capture transport only after the callback settled — a floating
   *   (un-awaited) attempt fired as the callback returns, whose signing path spans several
   *   microtasks past the settle microtask, or leaked callback work beginning later (e.g. still
   *   awaiting a remote signer) — cannot be caught at prepare time; it poisons the payload
   *   instead: the attempt's own promise rejects, and `submitPrepared` re-checks the poison flag
   *   synchronously before posting and rejects a poisoned payload.
   * - The poison guard is in-process only: the payload-to-state link lives in a `WeakMap`, so
   *   serializing and re-parsing a payload silently drops the guard.
   * - `submitPrepared`'s re-check is a point-in-time check, not a happens-before guarantee: an
   *   attempt landing after the check but before or during the actual post is not caught.
   * - A leaked attempt whose promise is discarded (`void order(...)`) rejects unobserved — an
   *   unhandledRejection by definition. The rejection is delivered to the attempt's own promise;
   *   observing it is the leaker's responsibility, not something the SDK can prevent.
   *
   * @param run Callback that issues one Exchange API request (e.g. `(config) => order(config, params)`).
   * @return The signed request payload (`{ action, signature, nonce, ... }`), ready for {@linkcode submitPrepared}.
   *
   * @throws {ValidationError} When the request parameters fail validation (before signing).
   * @throws {HyperliquidError} When the callback issues zero or more than one request, targets a non-`exchange` endpoint, or issues a malformed request.
   * @throws {HyperliquidError} In bounded dispatch mode, or while bounded calls for the signer are outstanding.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { order } from "@bloxwap/hyperliquid/api/exchange";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * const prepared = await client.prepareRequest((config) =>
   *   order(config, {
   *     orders: [{ a: 0, b: true, p: "30000", s: "0.1", r: false, t: { limit: { tif: "Gtc" } } }],
   *     grouping: "na",
   *   }),
   * );
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/nonces-and-api-wallets#hyperliquid-nonces
   */
  prepareRequest<T>(run: (config: ExchangeConfig) => Promise<T>): Promise<PreparedExchangeRequest<T>> {
    return prepareRequest(this.config, run);
  }

  /**
   * Create a referral code.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.registerReferrer({ code: "..." });
   * ```
   */
  registerReferrer(
    params: RegisterReferrerParameters,
    opts?: RegisterReferrerOptions,
  ): Promise<RegisterReferrerSuccessResponse> {
    return registerReferrer(this.config, params, opts);
  }

  /**
   * Reserve additional rate-limited actions for a fee.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.reserveRequestWeight({ weight: 10 });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#reserve-additional-actions
   */
  reserveRequestWeight(
    params: ReserveRequestWeightParameters,
    opts?: ReserveRequestWeightOptions,
  ): Promise<ReserveRequestWeightSuccessResponse> {
    return reserveRequestWeight(this.config, params, opts);
  }

  /**
   * Schedule a cancel-all operation at a future time.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.scheduleCancel({ time: Date.now() + 10_000 });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#schedule-cancel-dead-mans-switch
   */
  scheduleCancel(
    params?: ScheduleCancelParameters,
    opts?: ScheduleCancelOptions,
  ): Promise<ScheduleCancelSuccessResponse>;
  scheduleCancel(opts?: ScheduleCancelOptions): Promise<ScheduleCancelSuccessResponse>;
  scheduleCancel(
    paramsOrOpts?: ScheduleCancelParameters | ScheduleCancelOptions,
    maybeOpts?: ScheduleCancelOptions,
  ): Promise<ScheduleCancelSuccessResponse> {
    const isFirstArgParams = paramsOrOpts && "time" in paramsOrOpts;
    const params = isFirstArgParams ? paramsOrOpts : {};
    const opts = isFirstArgParams ? maybeOpts : (paramsOrOpts as ScheduleCancelOptions);
    return scheduleCancel(this.config, params, opts);
  }

  /**
   * Transfer tokens between different perp DEXs, spot balance, users, and/or sub-accounts.
   *
   * Like {@link agentSendAsset} but signed via EIP-712 by the principal (instead of as an L1 action by the agent wallet).
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.sendAsset({
   *   destination: "0x0000000000000000000000000000000000000001",
   *   sourceDex: "",
   *   destinationDex: "test",
   *   token: "USDC:0xeb62eee3685fc4c43992febcd9e75443",
   *   amount: "1",
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#send-asset
   */
  sendAsset(params: SendAssetParameters, opts?: SendAssetOptions): Promise<SendAssetSuccessResponse> {
    return sendAsset(this.config, params, opts);
  }

  /**
   * Transfer tokens from Core to EVM with an additional data payload for `ICoreReceiveWithData` contracts.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.sendToEvmWithData({
   *   token: "USDC",
   *   amount: "1",
   *   sourceDex: "spot",
   *   destinationRecipient: "0x...",
   *   addressEncoding: "hex",
   *   destinationChainId: 42161,
   *   gasLimit: 200000,
   *   data: "0x",
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#send-to-evm-with-data
   */
  sendToEvmWithData(
    params: SendToEvmWithDataParameters,
    opts?: SendToEvmWithDataOptions,
  ): Promise<SendToEvmWithDataSuccessResponse> {
    return sendToEvmWithData(this.config, params, opts);
  }

  /**
   * Set the display name in the leaderboard.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.setDisplayName({ displayName: "..." });
   * ```
   */
  setDisplayName(
    params: SetDisplayNameParameters,
    opts?: SetDisplayNameOptions,
  ): Promise<SetDisplayNameSuccessResponse> {
    return setDisplayName(this.config, params, opts);
  }

  /**
   * Set a referral code.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.setReferrer({ code: "..." });
   * ```
   */
  setReferrer(params: SetReferrerParameters, opts?: SetReferrerOptions): Promise<SetReferrerSuccessResponse> {
    return setReferrer(this.config, params, opts);
  }

  /**
   * Deploying HIP-1 and HIP-2 assets.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.spotDeploy({
   *   registerToken2: {
   *     spec: {
   *       name: "USDC",
   *       szDecimals: 8,
   *       weiDecimals: 8,
   *     },
   *     maxGas: 1000000,
   *     fullName: "USD Coin",
   *   },
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/deploying-hip-1-and-hip-2-assets
   */
  spotDeploy(params: SpotDeployParameters, opts?: SpotDeployOptions): Promise<SpotDeploySuccessResponse> {
    return spotDeploy(this.config, params, opts);
  }

  /**
   * Send spot assets to another address.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.spotSend({
   *   destination: "0x...",
   *   token: "USDC:0xeb62eee3685fc4c43992febcd9e75443",
   *   amount: "1",
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#core-spot-transfer
   */
  spotSend(params: SpotSendParameters, opts?: SpotSendOptions): Promise<SpotSendSuccessResponse> {
    return spotSend(this.config, params, opts);
  }

  /**
   * Opt out of spot dusting.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.spotUser({ toggleSpotDusting: { optOut: false } });
   * ```
   */
  spotUser(params: SpotUserParameters, opts?: SpotUserOptions): Promise<SpotUserSuccessResponse> {
    return spotUser(this.config, params, opts);
  }

  /**
   * Transfer native token from the user spot account into staking for delegating to validators.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.stakingDeposit({ wei: 1 * 1e8 });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#deposit-into-staking
   */
  stakingDeposit(
    params: StakingDepositParameters,
    opts?: StakingDepositOptions,
  ): Promise<StakingDepositSuccessResponse> {
    return stakingDeposit(this.config, params, opts);
  }

  /**
   * Permanently disable a linked trading user, locking its funds.
   * Sent by the staking user. After 1 year of locking, funds from the trading user are automatically
   * transferred to the staking user. **This action is irreversible.**
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.stakingLinkDisableTradingUser({ tradingUser: "0x..." });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/trading/fees#staking-linking
   */
  stakingLinkDisableTradingUser(
    params: StakingLinkDisableTradingUserParameters,
    opts?: StakingLinkDisableTradingUserOptions,
  ): Promise<StakingLinkDisableTradingUserSuccessResponse> {
    return stakingLinkDisableTradingUser(this.config, params, opts);
  }

  /**
   * Transfer native token from staking into the user's spot account.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.stakingWithdraw({ wei: 1 * 1e8 });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#withdraw-from-staking
   */
  stakingWithdraw(
    params: StakingWithdrawParameters,
    opts?: StakingWithdrawOptions,
  ): Promise<StakingWithdrawSuccessResponse> {
    return stakingWithdraw(this.config, params, opts);
  }

  /**
   * Modify a sub-account.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.subAccountModify({ subAccountUser: "0x...", name: "..." });
   * ```
   */
  subAccountModify(
    params: SubAccountModifyParameters,
    opts?: SubAccountModifyOptions,
  ): Promise<SubAccountModifySuccessResponse> {
    return subAccountModify(this.config, params, opts);
  }

  /**
   * Transfer between sub-accounts (spot).
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.subAccountSpotTransfer({
   *   subAccountUser: "0x...",
   *   isDeposit: true,
   *   token: "USDC:0xeb62eee3685fc4c43992febcd9e75443",
   *   amount: "1",
   * });
   * ```
   */
  subAccountSpotTransfer(
    params: SubAccountSpotTransferParameters,
    opts?: SubAccountSpotTransferOptions,
  ): Promise<SubAccountSpotTransferSuccessResponse> {
    return subAccountSpotTransfer(this.config, params, opts);
  }

  /**
   * Transfer between sub-accounts (perpetual).
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.subAccountTransfer({
   *   subAccountUser: "0x...",
   *   isDeposit: true,
   *   usd: 1 * 1e6,
   * });
   * ```
   */
  subAccountTransfer(
    params: SubAccountTransferParameters,
    opts?: SubAccountTransferOptions,
  ): Promise<SubAccountTransferSuccessResponse> {
    return subAccountTransfer(this.config, params, opts);
  }

  /**
   * Submit a previously prepared (signed) Exchange request.
   *
   * Posts a payload built by {@linkcode prepareRequest} to the Exchange endpoint as-is: no
   * re-validation, no re-signing, no nonce refresh. The payload must be submitted through the same
   * network (testnet vs mainnet) it was signed for — the signature commits to it.
   *
   * If the prepare callback leaked a request attempt that began after `prepareRequest` returned,
   * the payload is poisoned (best-effort, in-process guard) and submission rejects with a
   * `HyperliquidError` — discard it and prepare again. The poison re-check is a point-in-time
   * check immediately before posting, not a happens-before guarantee.
   *
   * @param prepared The signed request payload returned by {@linkcode prepareRequest}.
   * @param opts Request execution options.
   * @return The API response.
   *
   * @throws {HyperliquidError} When the payload was poisoned by a request attempted after it was produced.
   * @throws {HyperliquidError} In bounded dispatch mode, or while bounded calls for the signer are outstanding.
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response (e.g. a stale nonce).
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.submitPrepared(prepared);
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint
   */
  submitPrepared<T>(prepared: PreparedExchangeRequest<T>, opts?: SubmitPreparedOptions): Promise<T> {
    return submitPrepared(this.config, prepared, opts);
  }

  /**
   * Delegate or undelegate native tokens to or from a validator.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.tokenDelegate({
   *   validator: "0x...",
   *   isUndelegate: true,
   *   wei: 1 * 1e8,
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#delegate-or-undelegate-stake-from-validator
   */
  tokenDelegate(params: TokenDelegateParameters, opts?: TokenDelegateOptions): Promise<TokenDelegateSuccessResponse> {
    return tokenDelegate(this.config, params, opts);
  }

  /**
   * Top up isolated margin by targeting a specific leverage.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.topUpIsolatedOnlyMargin({ asset: 0, leverage: "0.5" });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#update-isolated-margin
   */
  topUpIsolatedOnlyMargin(
    params: CoinTopUpIsolatedOnlyMarginParameters,
    opts?: TopUpIsolatedOnlyMarginOptions,
  ): Promise<TopUpIsolatedOnlyMarginSuccessResponse> {
    if (params.coin === undefined) {
      return topUpIsolatedOnlyMargin(this.config, params as TopUpIsolatedOnlyMarginParameters, opts);
    }
    return resolveCoinRefs(this.config, [params], "asset").then(([resolved]) =>
      topUpIsolatedOnlyMargin(this.config, resolved as TopUpIsolatedOnlyMarginParameters, opts),
    );
  }

  /**
   * Place a trailing stop order.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful variant of {@link TrailingStopResponse} without error status.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * const data = await client.trailingStop({
   *   asset: 0,
   *   isBuy: true,
   *   sz: "0.1",
   *   reduceOnly: false,
   *   retracement: { pct: "1.234%" },
   *   activationPx: "30000",
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#place-a-trailing-stop-order
   */
  trailingStop(params: CoinTrailingStopParameters, opts?: TrailingStopOptions): Promise<TrailingStopSuccessResponse> {
    if (params.coin === undefined) {
      return trailingStop(this.config, params as TrailingStopParameters, opts);
    }
    return resolveCoinRefs(this.config, [params], "asset").then(([resolved]) =>
      trailingStop(this.config, resolved as TrailingStopParameters, opts),
    );
  }

  /**
   * Cancel a TWAP order.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful variant of {@link TwapCancelResponse} without error status.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.twapCancel({ a: 0, t: 1 });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#cancel-a-twap-order
   */
  twapCancel(params: CoinTwapCancelParameters, opts?: TwapCancelOptions): Promise<TwapCancelSuccessResponse> {
    if (params.coin === undefined) {
      return twapCancel(this.config, params as TwapCancelParameters, opts);
    }
    return resolveCoinRefs(this.config, [params], "a").then(([resolved]) =>
      twapCancel(this.config, resolved as TwapCancelParameters, opts),
    );
  }

  /**
   * Place a TWAP order.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful variant of {@link TwapOrderResponse} without error status.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * const data = await client.twapOrder({
   *   twap: {
   *     a: 0,
   *     b: true,
   *     s: "1",
   *     r: false,
   *     m: 10,
   *     t: true,
   *   },
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#place-a-twap-order
   */
  twapOrder(params: CoinTwapOrderParameters, opts?: TwapOrderOptions): Promise<TwapOrderSuccessResponse> {
    if (params.twap?.coin === undefined) {
      return twapOrder(this.config, params as TwapOrderParameters, opts);
    }
    return resolveCoinRefs(this.config, [params.twap], "a").then(([twap]) =>
      twapOrder(this.config, { ...params, twap } as TwapOrderParameters, opts),
    );
  }

  /**
   * Add or remove margin from isolated position.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.updateIsolatedMargin({ asset: 0, isBuy: true, ntli: 1 * 1e6 });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#update-isolated-margin
   */
  updateIsolatedMargin(
    params: CoinUpdateIsolatedMarginParameters,
    opts?: UpdateIsolatedMarginOptions,
  ): Promise<UpdateIsolatedMarginSuccessResponse> {
    if (params.coin === undefined) {
      return updateIsolatedMargin(this.config, params as UpdateIsolatedMarginParameters, opts);
    }
    return resolveCoinRefs(this.config, [params], "asset").then(([resolved]) =>
      updateIsolatedMargin(this.config, resolved as UpdateIsolatedMarginParameters, opts),
    );
  }

  /**
   * Update cross or isolated leverage on a coin.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.updateLeverage({ asset: 0, isCross: true, leverage: 5 });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#update-leverage
   */
  updateLeverage(
    params: CoinUpdateLeverageParameters,
    opts?: UpdateLeverageOptions,
  ): Promise<UpdateLeverageSuccessResponse> {
    if (params.coin === undefined) {
      return updateLeverage(this.config, params as UpdateLeverageParameters, opts);
    }
    return resolveCoinRefs(this.config, [params], "asset").then(([resolved]) =>
      updateLeverage(this.config, resolved as UpdateLeverageParameters, opts),
    );
  }

  /**
   * Transfer funds between spot account and perp account.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.usdClassTransfer({ amount: "1", toPerp: true });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#transfer-from-spot-account-to-perp-account-and-vice-versa
   */
  usdClassTransfer(
    params: UsdClassTransferParameters,
    opts?: UsdClassTransferOptions,
  ): Promise<UsdClassTransferSuccessResponse> {
    return usdClassTransfer(this.config, params, opts);
  }

  /**
   * Send USD to another address.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.usdSend({ destination: "0x...", amount: "1" });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#core-usdc-transfer
   */
  usdSend(params: UsdSendParameters, opts?: UsdSendOptions): Promise<UsdSendSuccessResponse> {
    return usdSend(this.config, params, opts);
  }

  /**
   * Enable/disable HIP-3 DEX abstraction.
   *
   * Signing: User-Signed EIP-712.
   *
   * @deprecated use {@linkcode userSetAbstraction} instead — will be removed in v1.0.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.userDexAbstraction({ user: "0x...", enabled: true });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#enable-hip-3-dex-abstraction
   */
  userDexAbstraction(
    params: UserDexAbstractionParameters,
    opts?: UserDexAbstractionOptions,
  ): Promise<UserDexAbstractionSuccessResponse> {
    return userDexAbstraction(this.config, params, opts);
  }

  /**
   * Manually split or merge outcome shares to convert between primary and dual balances.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example Split outcome
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.userOutcome({ splitOutcome: { outcome: 0, amount: "1" } });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#split-outcome
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#merge-outcome
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#merge-question
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#negate-outcome
   */
  userOutcome(params: UserOutcomeParameters, opts?: UserOutcomeOptions): Promise<UserOutcomeSuccessResponse> {
    return userOutcome(this.config, params, opts);
  }

  /**
   * Set user abstraction mode.
   *
   * Like {@link agentSetAbstraction} but signed via EIP-712 by the principal (instead of as an L1 action by the agent wallet).
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.userSetAbstraction({ user: "0x...", abstraction: "unifiedAccount" });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#set-user-abstraction
   */
  userSetAbstraction(
    params: UserSetAbstractionParameters,
    opts?: UserSetAbstractionOptions,
  ): Promise<UserSetAbstractionSuccessResponse> {
    return userSetAbstraction(this.config, params, opts);
  }

  /**
   * Enable/disable user portfolio margin.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.userPortfolioMargin({ user: "0x...", enabled: true });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/trading/portfolio-margin
   */
  userPortfolioMargin(
    params: UserPortfolioMarginParameters,
    opts?: UserPortfolioMarginOptions,
  ): Promise<UserPortfolioMarginSuccessResponse> {
    return userPortfolioMargin(this.config, params, opts);
  }

  /**
   * Action related to validator management.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.validatorAction({
   *   changeProfile: {
   *     node_ip: { Ip: "1.2.3.4" },
   *     name: "...",
   *     description: "...",
   *     unjailed: true,
   *     disable_delegations: false,
   *     commission_bps: null,
   *     signer: null,
   *   },
   * });
   * ```
   */
  validatorAction(
    params: ValidatorActionParameters,
    opts?: ValidatorActionOptions,
  ): Promise<ValidatorActionSuccessResponse> {
    return validatorAction(this.config, params, opts);
  }

  /**
   * Validator vote on risk-free rate for aligned quote asset.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.validatorL1Stream({ riskFreeRate: "0.05" });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#validator-vote-on-risk-free-rate-for-aligned-quote-asset
   */
  validatorL1Stream(
    params: ValidatorL1StreamParameters,
    opts?: ValidatorL1StreamOptions,
  ): Promise<ValidatorL1StreamSuccessResponse> {
    return validatorL1Stream(this.config, params, opts);
  }

  /**
   * Jail or unjail self as a validator signer.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example Jail self
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.validatorSignerAction({ jailSelf: null });
   * ```
   *
   * @example Unjail self
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.validatorSignerAction({ unjailSelf: null });
   * ```
   */
  validatorSignerAction(
    params: ValidatorSignerActionParameters,
    opts?: ValidatorSignerActionOptions,
  ): Promise<ValidatorSignerActionSuccessResponse> {
    return validatorSignerAction(this.config, params, opts);
  }

  /**
   * Distribute funds from a vault between followers.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.vaultDistribute({ vaultAddress: "0x...", usd: 10 * 1e6 });
   * ```
   */
  vaultDistribute(
    params: VaultDistributeParameters,
    opts?: VaultDistributeOptions,
  ): Promise<VaultDistributeSuccessResponse> {
    return vaultDistribute(this.config, params, opts);
  }

  /**
   * Modify a vault's configuration.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.vaultModify({
   *   vaultAddress: "0x...",
   *   allowDeposits: true,
   *   alwaysCloseOnWithdraw: false,
   * });
   * ```
   */
  vaultModify(params: VaultModifyParameters, opts?: VaultModifyOptions): Promise<VaultModifySuccessResponse> {
    return vaultModify(this.config, params, opts);
  }

  /**
   * Deposit or withdraw from a vault.
   *
   * Signing: L1 Action.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.vaultTransfer({
   *   vaultAddress: "0x...",
   *   isDeposit: true,
   *   usd: 10 * 1e6,
   * });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#deposit-or-withdraw-from-a-vault
   */
  vaultTransfer(params: VaultTransferParameters, opts?: VaultTransferOptions): Promise<VaultTransferSuccessResponse> {
    return vaultTransfer(this.config, params, opts);
  }

  /**
   * Initiate a withdrawal request.
   *
   * Signing: User-Signed EIP-712.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.withdraw({ destination: "0x...", amount: "1" });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#initiate-a-withdrawal-request
   */
  withdraw(params: WithdrawParameters, opts?: WithdrawOptions): Promise<WithdrawSuccessResponse> {
    return withdraw(this.config, params, opts);
  }

  /**
   * Initiate a withdrawal request.
   *
   * Signing: User-Signed EIP-712.
   *
   * @deprecated use {@linkcode withdraw} instead — will be removed in v1.0.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   *
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   *
   * @example
   * ```ts
   * import * as hl from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   *
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new hl.HttpTransport(); // or `WebSocketTransport`
   * const client = new hl.ExchangeClient({ transport, wallet });
   *
   * await client.withdraw3({ destination: "0x...", amount: "1" });
   * ```
   *
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/exchange-endpoint#initiate-a-withdrawal-request
   */
  withdraw3(params: Withdraw3Parameters, opts?: Withdraw3Options): Promise<Withdraw3SuccessResponse> {
    return withdraw3(this.config, params, opts);
  }
  /**
   * Deploy or settle outcomes for a venue (testnet-only).
   *
   * Signing: L1 Action. Keyword tuples must be sorted before signing.
   *
   * @param params Parameters specific to the API request.
   * @param opts Request execution options.
   * @return Successful response without specific data.
   * @throws {ValidationError} When the request parameters fail validation (before sending).
   * @throws {TransportError} When the transport layer throws an error.
   * @throws {ApiRequestError} When the API returns an unsuccessful response.
   * @example
   * ```ts
   * import { HttpTransport } from "@bloxwap/hyperliquid";
   * import { ExchangeClient } from "@bloxwap/hyperliquid";
   * import { privateKeyToAccount } from "viem/accounts";
   * const wallet = privateKeyToAccount("0x...");
   * const transport = new HttpTransport(); // or `WebSocketTransport`
   * const client = new ExchangeClient({ transport, wallet });
   * await client.outcomeDeploy({ venue: "ab", operation: { registerStandaloneOutcomeFromTemplate: { id: "abc", keywordToValue: [], deployerFeeScale: "1" } } });
   * ```
   * @see https://hyperliquid.gitbook.io/hyperliquid-docs/for-developers/api/hip-4-deployer-actions
   */
  outcomeDeploy(params: OutcomeDeployParameters, opts?: OutcomeDeployOptions): Promise<OutcomeDeploySuccessResponse> {
    return outcomeDeploy(this.config, params, opts);
  }
}

// ============================================================
// Type Re-exports
// ============================================================

export {
  type ApiBulkErrorResponse,
  type ApiDataErrorResponse,
  type ApiErrorResponse,
  type ApiExplorerErrorResponse,
  ApiRequestError,
  type ApiSingleErrorResponse,
  type ApiTopLevelErrorResponse,
  type ExchangeConfig,
  type ExchangeMultiSigConfig,
  type ExchangeSingleWalletConfig,
} from "./_methods/_base/mod.ts";

export type {
  ActivateOutcomeDeployerOptions,
  ActivateOutcomeDeployerParameters,
  ActivateOutcomeDeployerSuccessResponse,
} from "./_methods/activateOutcomeDeployer.ts";
export type {
  AgentEnableDexAbstractionOptions,
  AgentEnableDexAbstractionSuccessResponse,
} from "./_methods/agentEnableDexAbstraction.ts";
export type {
  AgentSendAssetOptions,
  AgentSendAssetParameters,
  AgentSendAssetSuccessResponse,
} from "./_methods/agentSendAsset.ts";
export type {
  AgentSetAbstractionOptions,
  AgentSetAbstractionParameters,
  AgentSetAbstractionSuccessResponse,
} from "./_methods/agentSetAbstraction.ts";
export type {
  ApproveAgentOptions,
  ApproveAgentParameters,
  ApproveAgentSuccessResponse,
} from "./_methods/approveAgent.ts";
export type {
  ApproveBuilderFeeOptions,
  ApproveBuilderFeeParameters,
  ApproveBuilderFeeSuccessResponse,
} from "./_methods/approveBuilderFee.ts";
export type {
  AuthorizeAqav2RoleOptions,
  AuthorizeAqav2RoleParameters,
  AuthorizeAqav2RoleSuccessResponse,
} from "./_methods/authorizeAqav2Role.ts";
export type { BatchModifyOptions, BatchModifyParameters, BatchModifySuccessResponse } from "./_methods/batchModify.ts";
export type { BorrowLendOptions, BorrowLendParameters, BorrowLendSuccessResponse } from "./_methods/borrowLend.ts";
export type { CancelOptions, CancelParameters, CancelSuccessResponse } from "./_methods/cancel.ts";
export type {
  CancelByCloidOptions,
  CancelByCloidParameters,
  CancelByCloidSuccessResponse,
} from "./_methods/cancelByCloid.ts";
export type { CDepositOptions, CDepositParameters, CDepositSuccessResponse } from "./_methods/cDeposit.ts";
export type { CDeposit2Options, CDeposit2Parameters, CDeposit2SuccessResponse } from "./_methods/cDeposit2.ts";
export type { ClaimRewardsOptions, ClaimRewardsSuccessResponse } from "./_methods/claimRewards.ts";
export type {
  ConvertToMultiSigUserOptions,
  ConvertToMultiSigUserParameters,
  ConvertToMultiSigUserSuccessResponse,
} from "./_methods/convertToMultiSigUser.ts";
export type {
  CreateSubAccountOptions,
  CreateSubAccountParameters,
  CreateSubAccountSuccessResponse,
} from "./_methods/createSubAccount.ts";
export type { CreateVaultOptions, CreateVaultParameters, CreateVaultSuccessResponse } from "./_methods/createVault.ts";
export type {
  CSignerActionOptions,
  CSignerActionParameters,
  CSignerActionSuccessResponse,
} from "./_methods/cSignerAction.ts";
export type {
  CValidatorActionOptions,
  CValidatorActionParameters,
  CValidatorActionSuccessResponse,
} from "./_methods/cValidatorAction.ts";
export type { CWithdrawOptions, CWithdrawParameters, CWithdrawSuccessResponse } from "./_methods/cWithdraw.ts";
export type {
  EvmUserModifyOptions,
  EvmUserModifyParameters,
  EvmUserModifySuccessResponse,
} from "./_methods/evmUserModify.ts";
export type {
  FinalizeEvmContractOptions,
  FinalizeEvmContractParameters,
  FinalizeEvmContractSuccessResponse,
} from "./_methods/finalizeEvmContract.ts";
export type {
  GossipPriorityBidOptions,
  GossipPriorityBidParameters,
  GossipPriorityBidSuccessResponse,
} from "./_methods/gossipPriorityBid.ts";
export type {
  Hip3LiquidatorTransferOptions,
  Hip3LiquidatorTransferParameters,
  Hip3LiquidatorTransferSuccessResponse,
} from "./_methods/hip3LiquidatorTransfer.ts";
export type {
  LinkStakingUserOptions,
  LinkStakingUserParameters,
  LinkStakingUserSuccessResponse,
} from "./_methods/linkStakingUser.ts";
export type { ModifyOptions, ModifyParameters, ModifySuccessResponse } from "./_methods/modify.ts";
export type { NoopOptions, NoopParameters, NoopSuccessResponse } from "./_methods/noop.ts";
export type { OrderOptions, OrderParameters, OrderSuccessResponse } from "./_methods/order.ts";
export type { PerpDeployOptions, PerpDeployParameters, PerpDeploySuccessResponse } from "./_methods/perpDeploy.ts";
export type { PreparedExchangeRequest } from "./_methods/prepareRequest.ts";
export type {
  RegisterReferrerOptions,
  RegisterReferrerParameters,
  RegisterReferrerSuccessResponse,
} from "./_methods/registerReferrer.ts";
export type {
  ReserveRequestWeightOptions,
  ReserveRequestWeightParameters,
  ReserveRequestWeightSuccessResponse,
} from "./_methods/reserveRequestWeight.ts";
export type {
  ScheduleCancelOptions,
  ScheduleCancelParameters,
  ScheduleCancelSuccessResponse,
} from "./_methods/scheduleCancel.ts";
export type { SendAssetOptions, SendAssetParameters, SendAssetSuccessResponse } from "./_methods/sendAsset.ts";
export type {
  SendToEvmWithDataOptions,
  SendToEvmWithDataParameters,
  SendToEvmWithDataSuccessResponse,
} from "./_methods/sendToEvmWithData.ts";
export type {
  SetDisplayNameOptions,
  SetDisplayNameParameters,
  SetDisplayNameSuccessResponse,
} from "./_methods/setDisplayName.ts";
export type { SetReferrerOptions, SetReferrerParameters, SetReferrerSuccessResponse } from "./_methods/setReferrer.ts";
export type { SpotDeployOptions, SpotDeployParameters, SpotDeploySuccessResponse } from "./_methods/spotDeploy.ts";
export type { SpotSendOptions, SpotSendParameters, SpotSendSuccessResponse } from "./_methods/spotSend.ts";
export type { SpotUserOptions, SpotUserParameters, SpotUserSuccessResponse } from "./_methods/spotUser.ts";
export type {
  StakingDepositOptions,
  StakingDepositParameters,
  StakingDepositSuccessResponse,
} from "./_methods/stakingDeposit.ts";
export type {
  StakingLinkDisableTradingUserOptions,
  StakingLinkDisableTradingUserParameters,
  StakingLinkDisableTradingUserSuccessResponse,
} from "./_methods/stakingLinkDisableTradingUser.ts";
export type {
  StakingWithdrawOptions,
  StakingWithdrawParameters,
  StakingWithdrawSuccessResponse,
} from "./_methods/stakingWithdraw.ts";
export type {
  SubAccountModifyOptions,
  SubAccountModifyParameters,
  SubAccountModifySuccessResponse,
} from "./_methods/subAccountModify.ts";
export type {
  SubAccountSpotTransferOptions,
  SubAccountSpotTransferParameters,
  SubAccountSpotTransferSuccessResponse,
} from "./_methods/subAccountSpotTransfer.ts";
export type {
  SubAccountTransferOptions,
  SubAccountTransferParameters,
  SubAccountTransferSuccessResponse,
} from "./_methods/subAccountTransfer.ts";
export type { SubmitPreparedOptions } from "./_methods/submitPrepared.ts";
export type {
  TokenDelegateOptions,
  TokenDelegateParameters,
  TokenDelegateSuccessResponse,
} from "./_methods/tokenDelegate.ts";
export type {
  TopUpIsolatedOnlyMarginOptions,
  TopUpIsolatedOnlyMarginParameters,
  TopUpIsolatedOnlyMarginSuccessResponse,
} from "./_methods/topUpIsolatedOnlyMargin.ts";
export type {
  TrailingStopOptions,
  TrailingStopParameters,
  TrailingStopSuccessResponse,
} from "./_methods/trailingStop.ts";
export type { TwapCancelOptions, TwapCancelParameters, TwapCancelSuccessResponse } from "./_methods/twapCancel.ts";
export type { TwapOrderOptions, TwapOrderParameters, TwapOrderSuccessResponse } from "./_methods/twapOrder.ts";
export type {
  UpdateIsolatedMarginOptions,
  UpdateIsolatedMarginParameters,
  UpdateIsolatedMarginSuccessResponse,
} from "./_methods/updateIsolatedMargin.ts";
export type {
  UpdateLeverageOptions,
  UpdateLeverageParameters,
  UpdateLeverageSuccessResponse,
} from "./_methods/updateLeverage.ts";
export type {
  UsdClassTransferOptions,
  UsdClassTransferParameters,
  UsdClassTransferSuccessResponse,
} from "./_methods/usdClassTransfer.ts";
export type { UsdSendOptions, UsdSendParameters, UsdSendSuccessResponse } from "./_methods/usdSend.ts";
export type {
  UserDexAbstractionOptions,
  UserDexAbstractionOptions as UserDexAbstractionExchangeOptions,
  UserDexAbstractionParameters,
  UserDexAbstractionParameters as UserDexAbstractionExchangeParameters,
  UserDexAbstractionSuccessResponse,
  UserDexAbstractionSuccessResponse as UserDexAbstractionExchangeSuccessResponse,
} from "./_methods/userDexAbstraction.ts";
export type { UserOutcomeOptions, UserOutcomeParameters, UserOutcomeSuccessResponse } from "./_methods/userOutcome.ts";
export type {
  UserPortfolioMarginOptions,
  UserPortfolioMarginParameters,
  UserPortfolioMarginSuccessResponse,
} from "./_methods/userPortfolioMargin.ts";
export type {
  UserSetAbstractionOptions,
  UserSetAbstractionParameters,
  UserSetAbstractionSuccessResponse,
} from "./_methods/userSetAbstraction.ts";
export type {
  ValidatorActionOptions,
  ValidatorActionParameters,
  ValidatorActionSuccessResponse,
} from "./_methods/validatorAction.ts";
export type {
  ValidatorL1StreamOptions,
  ValidatorL1StreamParameters,
  ValidatorL1StreamSuccessResponse,
} from "./_methods/validatorL1Stream.ts";
export type {
  ValidatorSignerActionOptions,
  ValidatorSignerActionParameters,
  ValidatorSignerActionSuccessResponse,
} from "./_methods/validatorSignerAction.ts";
export type {
  VaultDistributeOptions,
  VaultDistributeParameters,
  VaultDistributeSuccessResponse,
} from "./_methods/vaultDistribute.ts";
export type { VaultModifyOptions, VaultModifyParameters, VaultModifySuccessResponse } from "./_methods/vaultModify.ts";
export type {
  VaultTransferOptions,
  VaultTransferParameters,
  VaultTransferSuccessResponse,
} from "./_methods/vaultTransfer.ts";
export type { WithdrawOptions, WithdrawParameters, WithdrawSuccessResponse } from "./_methods/withdraw.ts";
export type { Withdraw3Options, Withdraw3Parameters, Withdraw3SuccessResponse } from "./_methods/withdraw3.ts";

export type {
  OutcomeDeployParameters,
  OutcomeDeploySuccessResponse,
  OutcomeDeployOptions,
} from "./_methods/outcomeDeploy.ts";

export type { CanonicalAction, SignedAction, ActionOptions } from "../../actions/execution.ts";
