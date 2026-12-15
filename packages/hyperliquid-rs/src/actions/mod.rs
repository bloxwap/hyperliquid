//! Canonical immutable action builders (all 67 builders = 62 unique + 5 aliases),
//! explicit 3-stage `sign_action` / `submit_action` / `execute_action` pipeline,
//! and bounded [`OrderBatcher`].

pub mod order_batcher;

pub use order_batcher::{
    create_order_batcher, EnqueueOrderOptions, OrderBatcher, OrderBatcherOptions, PendingOrder,
};

use crate::api::exchange::client::{
    execute_l1_core, execute_user_signed_core, ExchangeConfig, ShellOutcome,
};
use crate::api::exchange::dispatch::assert_detached_allowed;
use crate::api::exchange::eip712_specs;
use crate::api::exchange::types::*;
use crate::errors::{assert_success_response, HyperliquidError, Result};
use crate::signing::{CachedL1Action, Eip712TypeSpec};
use crate::transport::base::Endpoint;
use crate::transport::runtime::SystemRuntime;
use crate::types::Signature;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::fmt;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Transform applied to a completed user-signed action immediately before wire emission
/// (e.g. omitting `agentName` on unnamed `approveAgent`, or compacting `userSetAbstraction`
/// for multi-sig `payload.action`).
pub(crate) type PayloadTransform = fn(&Value) -> Value;

#[derive(Clone)]
pub(crate) enum ActionKind {
    L1 {
        cached: Option<Arc<CachedL1Action>>,
        pre_serialized_json: Option<Arc<String>>,
    },
    UserSigned {
        spec: &'static Eip712TypeSpec,
    },
}

/// Validated, SDK-owned immutable exchange action produced by `build_*` functions.
///
/// Reusing one `CanonicalAction` across repeated `execute_action` / `sign_action` calls reuses
/// its pre-encoded L1 MessagePack bytes (plus a resumable Keccak-256 prefix checkpoint when
/// `>= 272` bytes) and its pre-serialized JSON fragment for bulk actions (`>= 8` elements).
#[derive(Clone)]
pub struct CanonicalAction {
    payload: Arc<Value>,
    pub(crate) kind: ActionKind,
    pub(crate) fixed_nonce: Option<u64>,
    pub(crate) to_single_payload_action: Option<PayloadTransform>,
    pub(crate) to_multi_sig_payload_action: Option<PayloadTransform>,
}

impl fmt::Debug for CanonicalAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CanonicalAction")
            .field("type", &self.action_type())
            .field("kind", if self.is_l1() { &"l1" } else { &"user" })
            .field("fixed_nonce", &self.fixed_nonce)
            .field("payload", &self.payload)
            .finish()
    }
}

impl CanonicalAction {
    fn new_l1(payload: Value, fixed_nonce: Option<u64>) -> Result<Self> {
        let is_dynamic_nonce = matches!(
            payload.get("type").and_then(Value::as_str),
            Some("createVault" | "agentSendAsset")
        );
        let cached = if is_dynamic_nonce {
            None
        } else {
            Some(Arc::new(CachedL1Action::new(&payload)?))
        };
        let is_bulk = payload.as_object().is_some_and(|obj| {
            obj.values()
                .any(|v| v.as_array().is_some_and(|arr| arr.len() >= 8))
        });
        let pre_serialized_json = if is_bulk && !is_dynamic_nonce {
            Some(Arc::new(serde_json::to_string(&payload)?))
        } else {
            None
        };
        Ok(Self {
            payload: Arc::new(payload),
            kind: ActionKind::L1 {
                cached,
                pre_serialized_json,
            },
            fixed_nonce,
            to_single_payload_action: None,
            to_multi_sig_payload_action: None,
        })
    }

    fn new_user_signed(
        payload: Value,
        spec: &'static Eip712TypeSpec,
        to_single_payload_action: Option<PayloadTransform>,
        to_multi_sig_payload_action: Option<PayloadTransform>,
    ) -> Self {
        Self {
            payload: Arc::new(payload),
            kind: ActionKind::UserSigned { spec },
            fixed_nonce: None,
            to_single_payload_action,
            to_multi_sig_payload_action,
        }
    }

    /// Borrow the immutable canonical wire payload.
    #[inline]
    pub fn payload(&self) -> &Value {
        &self.payload
    }

    /// Action `"type"` discriminator string.
    #[inline]
    pub fn action_type(&self) -> &str {
        self.payload
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
    }

    /// Returns `true` if this is an L1 action.
    #[inline]
    pub fn is_l1(&self) -> bool {
        matches!(self.kind, ActionKind::L1 { .. })
    }

    /// Returns `true` if this is a user-signed EIP-712 action.
    #[inline]
    pub fn is_user_signed(&self) -> bool {
        matches!(self.kind, ActionKind::UserSigned { .. })
    }

    /// Borrow the cached pre-encoded L1 MessagePack + Keccak checkpoint, when available.
    #[inline]
    pub fn cached_l1(&self) -> Option<&CachedL1Action> {
        match &self.kind {
            ActionKind::L1 { cached, .. } => cached.as_deref(),
            ActionKind::UserSigned { .. } => None,
        }
    }

    /// Borrow the pre-serialized JSON action fragment (populated for bulk L1 actions).
    #[inline]
    pub fn pre_serialized_json(&self) -> Option<&str> {
        match &self.kind {
            ActionKind::L1 {
                pre_serialized_json,
                ..
            } => pre_serialized_json.as_deref().map(String::as_str),
            ActionKind::UserSigned { .. } => None,
        }
    }

    /// Return the static EIP-712 type spec for user-signed actions (`None` for L1 actions).
    #[inline]
    pub fn eip712_spec(&self) -> Option<&'static Eip712TypeSpec> {
        match &self.kind {
            ActionKind::UserSigned { spec } => Some(spec),
            ActionKind::L1 { .. } => None,
        }
    }

    /// Fixed nonce override (set only for `noop`).
    #[inline]
    pub fn fixed_nonce(&self) -> Option<u64> {
        self.fixed_nonce
    }
}

/// Immutable signed Exchange request envelope produced by [`sign_action`].
///
/// Tracks the target network (`is_testnet`) and signer lane key (`signing_key`) outside the
/// wire payload, and retains a pre-serialized wire JSON string for zero-reencode submission.
#[derive(Debug, Clone)]
pub struct SignedAction {
    action: Arc<Value>,
    signature: Signature,
    nonce: u64,
    vault_address: Option<String>,
    expires_after: Option<u64>,
    is_testnet: bool,
    signing_key: String,
    envelope_value: Arc<Value>,
    pre_serialized_json: Arc<String>,
}

impl SignedAction {
    /// Borrow the signed wire action (canonical L1/user-signed object or multi-sig wrapper).
    #[inline]
    pub fn action(&self) -> &Value {
        &self.action
    }

    /// Borrow the leader ECDSA signature.
    #[inline]
    pub fn signature(&self) -> &Signature {
        &self.signature
    }

    /// Consumed millisecond nonce.
    #[inline]
    pub fn nonce(&self) -> u64 {
        self.nonce
    }

    /// Optional vault/sub-account address included in the signature.
    #[inline]
    pub fn vault_address(&self) -> Option<&str> {
        self.vault_address.as_deref()
    }

    /// Optional expiration millisecond timestamp included in the signature.
    #[inline]
    pub fn expires_after(&self) -> Option<u64> {
        self.expires_after
    }

    /// Whether this request was signed for testnet.
    #[inline]
    pub fn is_testnet(&self) -> bool {
        self.is_testnet
    }

    /// Signer-network lane key (`"${leader_address}:${is_testnet}"`).
    #[inline]
    pub fn signing_key(&self) -> &str {
        &self.signing_key
    }

    /// Borrow the full wire JSON `Value` (`{ action, signature, nonce, vaultAddress?, expiresAfter? }`).
    #[inline]
    pub fn to_wire_value(&self) -> &Value {
        &self.envelope_value
    }

    /// Borrow the pre-serialized wire JSON string.
    #[inline]
    pub fn to_wire_json(&self) -> &str {
        &self.pre_serialized_json
    }
}

// ============================================================================
// 3-Stage Execution API: `sign_action`, `submit_action`, `execute_action`
// ============================================================================

async fn run_canonical(
    config: &ExchangeConfig,
    action: &CanonicalAction,
    opts: &ExchangeRequestOptions,
    prepare_only: bool,
) -> Result<ShellOutcome> {
    match &action.kind {
        ActionKind::L1 {
            cached,
            pre_serialized_json,
        } => {
            execute_l1_core(
                config,
                action.payload.as_ref().clone(),
                cached.as_deref(),
                pre_serialized_json.as_deref().map(String::as_str),
                action.fixed_nonce,
                opts,
                prepare_only,
            )
            .await
        }
        ActionKind::UserSigned { spec } => {
            execute_user_signed_core(
                config,
                action.payload.as_ref().clone(),
                spec,
                action.to_single_payload_action,
                action.to_multi_sig_payload_action,
                opts,
                prepare_only,
            )
            .await
        }
    }
}

/// Allocate a nonce and sign a validated [`CanonicalAction`] without posting it.
///
/// Fails if bounded dispatch policy is configured or a bounded lane is active for the signer.
pub async fn sign_action(
    config: &ExchangeConfig,
    action: &CanonicalAction,
    opts: impl Into<Option<ExchangeRequestOptions>>,
) -> Result<SignedAction> {
    let opts = opts.into().unwrap_or_default();
    let prepared = match run_canonical(config, action, &opts, true).await? {
        ShellOutcome::Prepared(p) => p,
        ShellOutcome::Response(_) => unreachable!(),
    };

    let signing_key = prepared
        .signing_key
        .clone()
        .ok_or_else(|| HyperliquidError::general("Signed request missing signing context"))?;
    let envelope = prepared.to_wire_value();

    let raw_json = if let Some(action_json) = action.pre_serialized_json() {
        if prepared.action == *action.payload {
            build_exchange_envelope_raw_json(
                action_json,
                &prepared.signature,
                prepared.nonce,
                prepared.vault_address.as_deref(),
                prepared.expires_after,
            )
        } else {
            serde_json::to_string(&envelope)?
        }
    } else {
        serde_json::to_string(&envelope)?
    };

    Ok(SignedAction {
        action: Arc::new(prepared.action),
        signature: prepared.signature,
        nonce: prepared.nonce,
        vault_address: prepared.vault_address,
        expires_after: prepared.expires_after,
        is_testnet: prepared.is_testnet,
        signing_key,
        envelope_value: Arc::new(envelope),
        pre_serialized_json: Arc::new(raw_json),
    })
}

/// Submit a previously signed [`SignedAction`] without re-signing.
///
/// Enforces network parity (`signed.is_testnet() == config.transport.is_testnet()`) and rejects
/// detached submission under bounded dispatch mode or an active bounded lane.
pub async fn submit_action(
    config: &ExchangeConfig,
    signed: &SignedAction,
    cancel: impl Into<Option<CancellationToken>>,
) -> Result<Value> {
    if signed.is_testnet != config.transport.is_testnet() {
        return Err(HyperliquidError::general(
            "Signed request ownership or network mismatch; rebuild and sign for this network",
        ));
    }
    assert_detached_allowed(&signed.signing_key, config.dispatch_policy)?;

    let response = config
        .transport
        .request_raw_json(
            Endpoint::Exchange,
            signed.pre_serialized_json.as_ref().clone(),
            &signed.envelope_value,
            cancel.into(),
        )
        .await?;
    assert_success_response(&response)?;
    Ok(response)
}

/// Typed convenience wrapper around [`submit_action`].
pub async fn submit_action_typed<R: DeserializeOwned>(
    config: &ExchangeConfig,
    signed: &SignedAction,
    cancel: impl Into<Option<CancellationToken>>,
) -> Result<R> {
    let raw = submit_action(config, signed, cancel).await?;
    Ok(serde_json::from_value(raw)?)
}

/// Execute a reusable validated [`CanonicalAction`] through the coordinated signing & dispatch shell.
pub async fn execute_action(
    config: &ExchangeConfig,
    action: &CanonicalAction,
    opts: impl Into<Option<ExchangeRequestOptions>>,
) -> Result<Value> {
    let opts = opts.into().unwrap_or_default();
    match run_canonical(config, action, &opts, false).await? {
        ShellOutcome::Response(v) => Ok(v),
        ShellOutcome::Prepared(_) => unreachable!(),
    }
}

/// Typed convenience wrapper around [`execute_action`].
pub async fn execute_action_typed<R: DeserializeOwned>(
    config: &ExchangeConfig,
    action: &CanonicalAction,
    opts: impl Into<Option<ExchangeRequestOptions>>,
) -> Result<R> {
    let raw = execute_action(config, action, opts).await?;
    Ok(serde_json::from_value(raw)?)
}

// ============================================================================
// ALL 67 Canonical Action Builders (62 unique + 5 aliases)
// ============================================================================

/// 1/67 `activateOutcomeDeployer` (L1).
pub fn build_activate_outcome_deployer(
    params: ActivateOutcomeDeployerAction,
) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_activate_outcome_deployer(&params, false)?, None)
}

/// 2/67 `agentEnableDexAbstraction` (L1).
pub fn build_agent_enable_dex_abstraction() -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_agent_enable_dex_abstraction(), None)
}

/// 3/67 `agentSendAsset` (L1; `nonce` injected at execution time).
pub fn build_agent_send_asset(params: AgentSendAssetParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_agent_send_asset(&params, false)?, None)
}

/// 4/67 `agentSetAbstraction` (L1).
pub fn build_agent_set_abstraction(params: AgentSetAbstractionParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_agent_set_abstraction(&params), None)
}

/// 5/67 `approveAgent` (EIP-712 User-Signed; enforces +180d `valid_until` guard).
pub fn build_approve_agent(params: ApproveAgentParams) -> Result<CanonicalAction> {
    build_approve_agent_at(params, SystemRuntime::shared().now_ms())
}

/// Deterministic-clock variant of [`build_approve_agent`].
pub fn build_approve_agent_at(params: ApproveAgentParams, now_ms: i64) -> Result<CanonicalAction> {
    let (action, is_unnamed) = wire_approve_agent(&params, now_ms, false)?;
    let transform = if is_unnamed {
        Some(omit_agent_name_transform as PayloadTransform)
    } else {
        None
    };
    Ok(CanonicalAction::new_user_signed(
        action,
        &eip712_specs::APPROVE_AGENT,
        transform,
        transform,
    ))
}

/// 6/67 `approveBuilderFee` (EIP-712 User-Signed).
pub fn build_approve_builder_fee(params: ApproveBuilderFeeParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_approve_builder_fee(&params, false)?,
        &eip712_specs::APPROVE_BUILDER_FEE,
        None,
        None,
    ))
}

/// 7/67 `authorizeAqav2Role` (L1).
pub fn build_authorize_aqav2_role(params: AuthorizeAqav2RoleParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_authorize_aqav2_role(&params), None)
}

/// 8/67 `batchModify` (L1; raw asset IDs only).
pub fn build_batch_modify(params: BatchModifyParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_batch_modify(&params, false)?, None)
}

/// 9/67 `borrowLend` (L1).
pub fn build_borrow_lend(params: BorrowLendParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_borrow_lend(&params, false)?, None)
}

/// 10/67 `cDeposit` (EIP-712 User-Signed).
pub fn build_c_deposit(params: CDepositParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_c_deposit(&params, false)?,
        &eip712_specs::C_DEPOSIT,
        None,
        None,
    ))
}

/// 11/67 `cDeposit2` (L1).
pub fn build_c_deposit2(params: CDeposit2Params) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_c_deposit2(&params, false)?, None)
}

/// 12/67 `cSignerAction` (L1, `"type": "CSignerAction"`).
pub fn build_c_signer_action(params: CSignerAction) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_c_signer_action(params), None)
}

/// 13/67 `cValidatorAction` (L1, `"type": "CValidatorAction"`).
pub fn build_c_validator_action(params: CValidatorAction) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_c_validator_action(&params, false)?, None)
}

/// 14/67 `cWithdraw` (EIP-712 User-Signed).
pub fn build_c_withdraw(params: CWithdrawParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_c_withdraw(&params, false)?,
        &eip712_specs::C_WITHDRAW,
        None,
        None,
    ))
}

/// 15/67 `cancel` (L1; raw asset IDs only).
pub fn build_cancel(params: CancelParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_cancel(&params, false)?, None)
}

/// 16/67 `cancelByCloid` (L1; raw asset IDs only).
pub fn build_cancel_by_cloid(params: CancelByCloidParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_cancel_by_cloid(&params, false)?, None)
}

/// 17/67 `claimRewards` (L1).
pub fn build_claim_rewards() -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_claim_rewards(), None)
}

/// 18/67 `convertToMultiSigUser` (EIP-712 User-Signed).
pub fn build_convert_to_multi_sig_user(
    params: ConvertToMultiSigUserParams,
) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_convert_to_multi_sig_user(&params, false)?,
        &eip712_specs::CONVERT_TO_MULTI_SIG_USER,
        None,
        None,
    ))
}

/// 19/67 `createSubAccount` (L1).
pub fn build_create_sub_account(params: CreateSubAccountParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_create_sub_account(&params, false)?, None)
}

/// 20/67 `createVault` (L1; `nonce` injected at execution time).
pub fn build_create_vault(params: CreateVaultParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_create_vault(&params, false)?, None)
}

/// 21/67 `evmUserModify` (L1).
pub fn build_evm_user_modify(params: EvmUserModifyParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_evm_user_modify(&params), None)
}

/// 22/67 `finalizeEvmContract` (L1).
pub fn build_finalize_evm_contract(params: FinalizeEvmContractParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_finalize_evm_contract(&params), None)
}

/// 23/67 `gossipPriorityBid` (L1).
pub fn build_gossip_priority_bid(params: GossipPriorityBidParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_gossip_priority_bid(&params, false)?, None)
}

/// 24/67 `hip3LiquidatorTransfer` (L1).
pub fn build_hip3_liquidator_transfer(
    params: Hip3LiquidatorTransferParams,
) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_hip3_liquidator_transfer(&params), None)
}

/// 25/67 `linkStakingUser` (EIP-712 User-Signed).
pub fn build_link_staking_user(params: LinkStakingUserParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_link_staking_user(&params, false)?,
        &eip712_specs::LINK_STAKING_USER,
        None,
        None,
    ))
}

/// 26/67 `modify` (L1; raw asset IDs only).
pub fn build_modify(params: ModifyParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_modify(&params, false)?, None)
}

/// 27/67 `noop` (L1; uses explicit `params.nonce`).
pub fn build_noop(params: NoopParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_noop(), Some(params.nonce))
}

/// 28/67 `order` (L1; raw asset IDs only).
pub fn build_order(params: OrderRequestParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_order(&params, false)?, None)
}

/// 29/67 `outcomeDeploy` (L1).
pub fn build_outcome_deploy(params: OutcomeDeployParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_outcome_deploy(&params, false)?, None)
}

/// 30/67 `perpDeploy` (L1).
pub fn build_perp_deploy(params: PerpDeployAction) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_perp_deploy(&params, false)?, None)
}

/// 31/67 `registerReferrer` (L1).
pub fn build_register_referrer(params: RegisterReferrerParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_register_referrer(&params, false)?, None)
}

/// 32/67 `reserveRequestWeight` (L1).
pub fn build_reserve_request_weight(params: ReserveRequestWeightParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_reserve_request_weight(&params, false)?, None)
}

/// 33/67 `scheduleCancel` (L1; enforces +5s `time` guard).
pub fn build_schedule_cancel(params: ScheduleCancelParams) -> Result<CanonicalAction> {
    build_schedule_cancel_at(params, SystemRuntime::shared().now_ms())
}

/// Deterministic-clock variant of [`build_schedule_cancel`].
pub fn build_schedule_cancel_at(
    params: ScheduleCancelParams,
    now_ms: i64,
) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_schedule_cancel(&params, now_ms)?, None)
}

/// 34/67 `sendAsset` (EIP-712 User-Signed).
pub fn build_send_asset(params: SendAssetParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_send_asset(&params, false)?,
        &eip712_specs::SEND_ASSET,
        None,
        None,
    ))
}

/// 35/67 `sendToEvmWithData` (EIP-712 User-Signed).
pub fn build_send_to_evm_with_data(params: SendToEvmWithDataParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_send_to_evm_with_data(&params, false)?,
        &eip712_specs::SEND_TO_EVM_WITH_DATA,
        None,
        None,
    ))
}

/// 36/67 `setDisplayName` (L1).
pub fn build_set_display_name(params: SetDisplayNameParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_set_display_name(&params, false)?, None)
}

/// 37/67 `setReferrer` (L1).
pub fn build_set_referrer(params: SetReferrerParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_set_referrer(&params, false)?, None)
}

/// 38/67 `spotDeploy` (L1).
pub fn build_spot_deploy(params: SpotDeployAction) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_spot_deploy(&params, false)?, None)
}

/// 39/67 `spotSend` (EIP-712 User-Signed, uses `time`).
pub fn build_spot_send(params: SpotSendParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_spot_send(&params, false)?,
        &eip712_specs::SPOT_SEND,
        None,
        None,
    ))
}

/// 40/67 `spotUser` (L1).
pub fn build_spot_user(params: SpotUserParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_spot_user(&params), None)
}

/// 41/67 `stakingLinkDisableTradingUser` (EIP-712 User-Signed).
pub fn build_staking_link_disable_trading_user(
    params: StakingLinkDisableTradingUserParams,
) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_staking_link_disable_trading_user(&params, false)?,
        &eip712_specs::STAKING_LINK_DISABLE_TRADING_USER,
        None,
        None,
    ))
}

/// 42/67 `subAccountModify` (L1).
pub fn build_sub_account_modify(params: SubAccountModifyParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_sub_account_modify(&params, false)?, None)
}

/// 43/67 `subAccountSpotTransfer` (L1).
pub fn build_sub_account_spot_transfer(
    params: SubAccountSpotTransferParams,
) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_sub_account_spot_transfer(&params, false)?, None)
}

/// 44/67 `subAccountTransfer` (L1).
pub fn build_sub_account_transfer(params: SubAccountTransferParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_sub_account_transfer(&params, false)?, None)
}

/// 45/67 `tokenDelegate` (EIP-712 User-Signed).
pub fn build_token_delegate(params: TokenDelegateParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_token_delegate(&params, false)?,
        &eip712_specs::TOKEN_DELEGATE,
        None,
        None,
    ))
}

/// 46/67 `topUpIsolatedOnlyMargin` (L1; raw asset IDs only).
pub fn build_top_up_isolated_only_margin(
    params: TopUpIsolatedOnlyMarginParams,
) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_top_up_isolated_only_margin(&params, false)?, None)
}

/// 47/67 `trailingStop` (L1; raw asset IDs only).
pub fn build_trailing_stop(params: TrailingStopParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_trailing_stop(&params, false)?, None)
}

/// 48/67 `twapCancel` (L1; raw asset IDs only).
pub fn build_twap_cancel(params: TwapCancelParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_twap_cancel(&params)?, None)
}

/// 49/67 `twapOrder` (L1; raw asset IDs only).
pub fn build_twap_order(params: TwapOrderParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_twap_order(&params, false)?, None)
}

/// 50/67 `updateIsolatedMargin` (L1; raw asset IDs only).
pub fn build_update_isolated_margin(params: UpdateIsolatedMarginParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_update_isolated_margin(&params)?, None)
}

/// 51/67 `updateLeverage` (L1; raw asset IDs only).
pub fn build_update_leverage(params: UpdateLeverageParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_update_leverage(&params, false)?, None)
}

/// 52/67 `usdClassTransfer` (EIP-712 User-Signed).
pub fn build_usd_class_transfer(params: UsdClassTransferParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_usd_class_transfer(&params, false)?,
        &eip712_specs::USD_CLASS_TRANSFER,
        None,
        None,
    ))
}

/// 53/67 `usdSend` (EIP-712 User-Signed, uses `time`).
pub fn build_usd_send(params: UsdSendParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_usd_send(&params, false)?,
        &eip712_specs::USD_SEND,
        None,
        None,
    ))
}

/// 54/67 `userDexAbstraction` (EIP-712 User-Signed).
pub fn build_user_dex_abstraction(params: UserDexAbstractionParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_user_dex_abstraction(&params, false)?,
        &eip712_specs::USER_DEX_ABSTRACTION,
        None,
        None,
    ))
}

/// 55/67 `userOutcome` (L1).
pub fn build_user_outcome(params: UserOutcomeAction) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_user_outcome(&params, false)?, None)
}

/// 56/67 `userPortfolioMargin` (EIP-712 User-Signed).
pub fn build_user_portfolio_margin(params: UserPortfolioMarginParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_user_portfolio_margin(&params, false)?,
        &eip712_specs::USER_PORTFOLIO_MARGIN,
        None,
        None,
    ))
}

/// 57/67 `userSetAbstraction` (EIP-712 User-Signed; maps to `"i"/"u"/"p"` in multi-sig payload).
pub fn build_user_set_abstraction(params: UserSetAbstractionParams) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_user_set_abstraction(&params, false)?,
        &eip712_specs::USER_SET_ABSTRACTION,
        None,
        Some(user_set_abstraction_multisig_transform),
    ))
}

/// 58/67 `validatorL1Stream` (L1).
pub fn build_validator_l1_stream(params: ValidatorL1StreamParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_validator_l1_stream(&params, false)?, None)
}

/// 59/67 `vaultDistribute` (L1).
pub fn build_vault_distribute(params: VaultDistributeParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_vault_distribute(&params, false)?, None)
}

/// 60/67 `vaultModify` (L1).
pub fn build_vault_modify(params: VaultModifyParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_vault_modify(&params, false)?, None)
}

/// 61/67 `vaultTransfer` (L1).
pub fn build_vault_transfer(params: VaultTransferParams) -> Result<CanonicalAction> {
    CanonicalAction::new_l1(wire_vault_transfer(&params, false)?, None)
}

/// 62/67 `withdraw3` (EIP-712 User-Signed, uses `time`).
pub fn build_withdraw3(params: Withdraw3Params) -> Result<CanonicalAction> {
    Ok(CanonicalAction::new_user_signed(
        wire_withdraw3(&params, false)?,
        &eip712_specs::WITHDRAW3,
        None,
        None,
    ))
}

// --- 5 Aliases (63..=67) ---

/// 63/67 `stakingDeposit` — alias of [`build_c_deposit`].
pub fn build_staking_deposit(params: StakingDepositParams) -> Result<CanonicalAction> {
    build_c_deposit(params)
}

/// 64/67 `stakingWithdraw` — alias of [`build_c_withdraw`].
pub fn build_staking_withdraw(params: StakingWithdrawParams) -> Result<CanonicalAction> {
    build_c_withdraw(params)
}

/// 65/67 `validatorAction` — alias of [`build_c_validator_action`].
pub fn build_validator_action(params: ValidatorAction) -> Result<CanonicalAction> {
    build_c_validator_action(params)
}

/// 66/67 `validatorSignerAction` — alias of [`build_c_signer_action`].
pub fn build_validator_signer_action(params: ValidatorSignerAction) -> Result<CanonicalAction> {
    build_c_signer_action(params)
}

/// 67/67 `withdraw` — alias of [`build_withdraw3`].
pub fn build_withdraw(params: WithdrawParams) -> Result<CanonicalAction> {
    build_withdraw3(params)
}
