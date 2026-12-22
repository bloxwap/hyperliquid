//! Typed client for the Hyperliquid Exchange API endpoint (all 73 methods):
//! - 20 User-Signed EIP-712 methods (17 unique + 3 aliases)
//! - 47 L1-Signed methods (45 unique + 2 aliases), including 11 `[coin]` symbol-resolving methods
//! - 6 Lifecycle / Prepared / Canonical methods (`warmup`, `prepare_request`, `submit_prepared`,
//!   `sign`, `submit`, `execute`).

use crate::actions::{
    execute_action, execute_action_typed, sign_action, submit_action, submit_action_typed,
    CanonicalAction, PayloadTransform, SignedAction,
};
use crate::api::exchange::dispatch::{
    assert_detached_allowed, dispatch_initiated_future, make_signing_key, needs_detached_check,
    reserve_dispatch,
};
use crate::api::exchange::eip712_specs::{self, try_nonce_field_name};
use crate::api::exchange::types::*;
use crate::errors::{assert_success_response, HyperliquidError, Result};
use crate::signing::{
    assert_expires_after_window, assert_nonce_window, sign_l1_action, sign_multi_sig_l1,
    sign_multi_sig_user_signed, sign_user_signed_action, warmup_signing, CachedL1Action,
    Eip712TypeSpec, NonceManager, PrivateKeyWallet, Wallet,
};
use crate::transport::base::{Endpoint, RequestTransport};
use crate::transport::runtime::{Runtime, SystemRuntime};
use crate::types::{normalize_address, normalize_hex, parse_hex_chain_id, Signature};
use crate::utils::{DexSelection, SymbolConverter};
use async_trait::async_trait;
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Number of validation warm-up passes run by [`ExchangeClient::warmup`].
const WARMUP_VALIDATIONS: usize = 3;

// ============================================================================
// Signer & Configuration
// ============================================================================

/// Signing credentials for [`ExchangeConfig`]: either a single wallet or a multi-sig quorum.
#[derive(Clone)]
pub enum ExchangeSigner {
    /// Single-wallet signer.
    Single(Arc<dyn Wallet>),
    /// Multi-sig signer set (`signers[0]` is the leader) acting on behalf of `multi_sig_user`.
    MultiSig {
        signers: Vec<Arc<dyn Wallet>>,
        multi_sig_user: String,
    },
}

impl fmt::Debug for ExchangeSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Single(w) => f
                .debug_struct("ExchangeSigner::Single")
                .field("address", &w.address())
                .finish(),
            Self::MultiSig {
                signers,
                multi_sig_user,
            } => {
                let addrs: Vec<&str> = signers.iter().map(|s| s.address()).collect();
                f.debug_struct("ExchangeSigner::MultiSig")
                    .field("signers", &addrs)
                    .field("multi_sig_user", multi_sig_user)
                    .finish()
            }
        }
    }
}

impl ExchangeSigner {
    /// Construct a single-wallet signer from any [`Wallet`].
    #[inline]
    pub fn single(wallet: impl Wallet + 'static) -> Self {
        Self::Single(Arc::new(wallet))
    }

    /// Construct a single-wallet signer from a `0x`-prefixed 32-byte hex private key.
    pub fn from_private_key(hex_key: &str) -> Result<Self> {
        let wallet = PrivateKeyWallet::from_hex(hex_key)?;
        Ok(Self::Single(Arc::new(wallet)))
    }

    /// Construct a validated multi-sig signer (`signers` must be non-empty and `multi_sig_user`
    /// must be a valid 42-char Ethereum address).
    pub fn multi_sig(
        signers: Vec<Arc<dyn Wallet>>,
        multi_sig_user: impl Into<String>,
    ) -> Result<Self> {
        if signers.is_empty() {
            return Err(HyperliquidError::wallet(
                "Multi-sig signer requires at least one wallet",
            ));
        }
        let user = normalize_address(&multi_sig_user.into())?;
        Ok(Self::MultiSig {
            signers,
            multi_sig_user: user,
        })
    }

    /// Validate signer invariants (non-empty multi-sig signers and valid `multi_sig_user`).
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Single(_) => Ok(()),
            Self::MultiSig {
                signers,
                multi_sig_user,
            } => {
                if signers.is_empty() {
                    return Err(HyperliquidError::wallet(
                        "Multi-sig signer requires at least one wallet",
                    ));
                }
                let _ = normalize_address(multi_sig_user)?;
                Ok(())
            }
        }
    }

    /// Return the leader wallet (`wallet` for single-sig, `signers[0]` for multi-sig).
    #[inline]
    pub fn leader(&self) -> Result<&Arc<dyn Wallet>> {
        match self {
            Self::Single(w) => Ok(w),
            Self::MultiSig { signers, .. } => signers.first().ok_or_else(|| {
                HyperliquidError::wallet("Multi-sig signer requires at least one wallet")
            }),
        }
    }
}

/// Configuration for [`ExchangeClient`] and standalone action execution helpers.
#[derive(Clone)]
pub struct ExchangeConfig {
    /// Request transport (`HttpTransport`, `WebSocketTransport`, `SplitTransport`, `HedgedTransport`, etc.).
    pub transport: Arc<dyn RequestTransport>,
    /// Single-wallet or multi-sig signer credentials.
    pub signer: ExchangeSigner,
    /// Per-`(signer, network)` dispatch ordering policy (default: [`DispatchPolicy::Ordered`]).
    pub dispatch_policy: DispatchPolicy,
    /// Wall/monotonic clock runtime (default: [`SystemRuntime::shared()`]).
    pub runtime: Arc<dyn Runtime>,
    /// Optional hex EIP-712 `signatureChainId` override (defaults to leader wallet's `chain_id()`).
    pub signature_chain_id: Option<String>,
    /// Optional default vault/sub-account address for L1 actions.
    pub default_vault_address: Option<String>,
    /// Optional default `expiresAfter` millisecond timestamp for L1 actions.
    pub default_expires_after: Option<u64>,
    /// Optional isolated [`NonceManager`] (defaults to [`NonceManager::global()`]).
    pub nonce_manager: Option<Arc<NonceManager>>,
    /// Optional preloaded [`SymbolConverter`] for `[coin]` resolution on [`ExchangeClient`].
    pub symbol_converter: Option<Arc<SymbolConverter>>,
}

impl fmt::Debug for ExchangeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExchangeConfig")
            .field("is_testnet", &self.transport.is_testnet())
            .field("signer", &self.signer)
            .field("dispatch_policy", &self.dispatch_policy)
            .field("signature_chain_id", &self.signature_chain_id)
            .field("default_vault_address", &self.default_vault_address)
            .field("default_expires_after", &self.default_expires_after)
            .field("has_custom_nonce_manager", &self.nonce_manager.is_some())
            .field("has_symbol_converter", &self.symbol_converter.is_some())
            .finish()
    }
}

impl ExchangeConfig {
    /// Construct a default `ExchangeConfig` using [`DispatchPolicy::Ordered`] and [`SystemRuntime`].
    pub fn new(transport: Arc<dyn RequestTransport>, signer: ExchangeSigner) -> Self {
        Self {
            transport,
            signer,
            dispatch_policy: DispatchPolicy::Ordered,
            runtime: SystemRuntime::shared(),
            signature_chain_id: None,
            default_vault_address: None,
            default_expires_after: None,
            nonce_manager: None,
            symbol_converter: None,
        }
    }

    #[inline]
    pub fn with_dispatch_policy(mut self, policy: DispatchPolicy) -> Self {
        self.dispatch_policy = policy;
        self
    }

    #[inline]
    pub fn with_runtime(mut self, runtime: Arc<dyn Runtime>) -> Self {
        self.runtime = runtime;
        self
    }

    #[inline]
    pub fn with_signature_chain_id(mut self, chain_id: impl Into<String>) -> Self {
        self.signature_chain_id = Some(chain_id.into());
        self
    }

    #[inline]
    pub fn with_default_vault_address(mut self, vault_address: impl Into<String>) -> Self {
        self.default_vault_address = Some(vault_address.into());
        self
    }

    #[inline]
    pub fn with_default_expires_after(mut self, expires_after: u64) -> Self {
        self.default_expires_after = Some(expires_after);
        self
    }

    #[inline]
    pub fn with_nonce_manager(mut self, nonce_manager: Arc<NonceManager>) -> Self {
        self.nonce_manager = Some(nonce_manager);
        self
    }

    #[inline]
    pub fn with_symbol_converter(mut self, symbol_converter: Arc<SymbolConverter>) -> Self {
        self.symbol_converter = Some(symbol_converter);
        self
    }

    #[inline]
    pub(crate) fn nonce_manager_ref(&self) -> &NonceManager {
        match &self.nonce_manager {
            Some(nm) => nm.as_ref(),
            None => NonceManager::global(),
        }
    }

    /// Resolve the canonical `"${leader_address}:${is_testnet}"` lane key.
    pub(crate) fn signing_key(&self) -> Result<String> {
        let leader = self.signer.leader()?;
        let addr = normalize_address(leader.address())?;
        Ok(make_signing_key(&addr, self.transport.is_testnet()))
    }

    /// Resolve and validate `signatureChainId` (from config override or leader wallet).
    pub(crate) fn resolve_signature_chain_id(&self) -> Result<String> {
        let raw = match &self.signature_chain_id {
            Some(cid) => cid.as_str(),
            None => self.signer.leader()?.chain_id(),
        };
        let norm = normalize_hex(raw)?;
        let _ = parse_hex_chain_id(&norm)?;
        Ok(norm)
    }
}

// ============================================================================
// Core Execution Shell (L1 & User-Signed)
// ============================================================================

/// Outcome of the common shell: either a raw validated JSON response or a prepared envelope.
pub(crate) enum ShellOutcome {
    Response(Value),
    Prepared(PreparedExchangeRequest),
}

/// Execute or prepare an L1 action.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_l1_core(
    config: &ExchangeConfig,
    action: Value,
    cached_l1: Option<&CachedL1Action>,
    pre_serialized_json: Option<&str>,
    fixed_nonce: Option<u64>,
    opts: &ExchangeRequestOptions,
    prepare_only: bool,
) -> Result<ShellOutcome> {
    config.signer.validate()?;

    if opts.cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
        return Err(HyperliquidError::transport("Request aborted"));
    }

    // Resolve and validate vaultAddress & expiresAfter BEFORE acquiring the nonce lock.
    let vault_raw = opts
        .vault_address
        .as_deref()
        .or(config.default_vault_address.as_deref());
    let vault_address = match vault_raw {
        Some(v) if !opts.skip_validation => Some(normalize_address(v)?),
        Some(v) => Some(v.to_owned()),
        None => None,
    };
    let expires_after = opts.expires_after.or(config.default_expires_after);
    if let Some(exp) = expires_after {
        // Always enforced even under `skip_validation: true`.
        assert_expires_after_window(exp, config.runtime.now_ms())?;
    }

    let is_testnet = config.transport.is_testnet();
    let key = config.signing_key()?;

    // Atomically check policy compatibility, allocate nonce, validate window, and claim slot.
    let (nonce, mut reservation) = reserve_dispatch(
        &key,
        config.dispatch_policy,
        prepare_only,
        fixed_nonce,
        config.nonce_manager_ref(),
        config.runtime.as_ref(),
    )?;

    // Inject allocated nonce into `createVault` and `agentSendAsset` actions.
    let is_dynamic_nonce_action = matches!(
        action.get("type").and_then(Value::as_str),
        Some("createVault" | "agentSendAsset")
    );
    let wire_action = if is_dynamic_nonce_action {
        let mut cloned = action;
        if let Some(obj) = cloned.as_object_mut() {
            obj.insert("nonce".to_owned(), Value::Number(nonce.into()));
        }
        cloned
    } else {
        action
    };

    // Sign completely OUTSIDE the per-key lock so concurrent callers sign in parallel.
    let (final_action, signature, use_pre_serialized) = match &config.signer {
        ExchangeSigner::Single(wallet) => {
            let sig = if !is_dynamic_nonce_action {
                if let Some(cached) = cached_l1 {
                    cached.sign(
                        wallet.as_ref(),
                        nonce,
                        vault_address.as_deref(),
                        expires_after,
                        is_testnet,
                    )?
                } else {
                    sign_l1_action(
                        wallet.as_ref(),
                        &wire_action,
                        nonce,
                        vault_address.as_deref(),
                        expires_after,
                        is_testnet,
                    )?
                }
            } else {
                sign_l1_action(
                    wallet.as_ref(),
                    &wire_action,
                    nonce,
                    vault_address.as_deref(),
                    expires_after,
                    is_testnet,
                )?
            };
            let pre_json = if !is_dynamic_nonce_action {
                pre_serialized_json
            } else {
                None
            };
            (wire_action, sig, pre_json)
        }
        ExchangeSigner::MultiSig {
            signers,
            multi_sig_user,
        } => {
            let chain_id = config.resolve_signature_chain_id()?;
            let (wrapper, outer_sig) = sign_multi_sig_l1(
                signers,
                multi_sig_user,
                &wire_action,
                nonce,
                vault_address.as_deref(),
                expires_after,
                &chain_id,
                is_testnet,
            )?;
            (wrapper, outer_sig, None)
        }
    };

    if opts.cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
        return Err(HyperliquidError::transport("Request aborted"));
    }

    if prepare_only {
        if let Some(exp) = expires_after {
            assert_expires_after_window(exp, config.runtime.now_ms())?;
        }
        return Ok(ShellOutcome::Prepared(PreparedExchangeRequest {
            action: final_action,
            signature,
            nonce,
            vault_address,
            expires_after,
            signing_key: Some(key),
            is_testnet,
            poison_state: None,
        }));
    }

    // Zero-hop fast path check: if there was no predecessor and Ordered mode, wait_turn returns
    // immediately without allocating a channel or yielding.
    let waited = reservation.wait_turn(opts.cancel.as_ref()).await?;

    // Re-check timestamp windows before handing to transport (always on waited or bounded calls).
    if waited || !reservation.is_zero_hop() {
        let dispatch_now = config.runtime.now_ms();
        assert_nonce_window(nonce, dispatch_now)?;
        if let Some(exp) = expires_after {
            assert_expires_after_window(exp, dispatch_now)?;
        }
    }

    let envelope = build_exchange_envelope_value(
        final_action,
        &signature,
        nonce,
        vault_address.as_deref(),
        expires_after,
    );

    let fut = if let Some(action_json) = use_pre_serialized {
        let raw_json = build_exchange_envelope_raw_json(
            action_json,
            &signature,
            nonce,
            vault_address.as_deref(),
            expires_after,
        );
        config
            .transport
            .request_raw_json(Endpoint::Exchange, raw_json, &envelope, opts.cancel.clone())
    } else {
        config
            .transport
            .request(Endpoint::Exchange, &envelope, opts.cancel.clone())
    };

    let response = dispatch_initiated_future(fut, || {
        reservation.on_dispatched();
    })
    .await?;

    // Release bounded slot after response settles (Ordered already released in `on_dispatched`).
    reservation.release();

    assert_success_response(&response)?;
    Ok(ShellOutcome::Response(response))
}

/// Execute or prepare a user-signed EIP-712 action.
pub(crate) async fn execute_user_signed_core(
    config: &ExchangeConfig,
    action: Value,
    spec: &'static Eip712TypeSpec,
    to_single_payload_action: Option<PayloadTransform>,
    to_multi_sig_payload_action: Option<PayloadTransform>,
    opts: &ExchangeRequestOptions,
    prepare_only: bool,
) -> Result<ShellOutcome> {
    config.signer.validate()?;

    if opts.vault_address.is_some() || opts.expires_after.is_some() {
        return Err(HyperliquidError::general(
            "User-signed actions do not support vaultAddress or expiresAfter",
        ));
    }

    if opts.cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
        return Err(HyperliquidError::transport("Request aborted"));
    }

    let nonce_field = try_nonce_field_name(spec)?;
    let signature_chain_id = config.resolve_signature_chain_id()?;
    let is_testnet = config.transport.is_testnet();
    let key = config.signing_key()?;

    let (nonce, mut reservation) = reserve_dispatch(
        &key,
        config.dispatch_policy,
        prepare_only,
        None,
        config.nonce_manager_ref(),
        config.runtime.as_ref(),
    )?;

    // Assemble canonical user-signed action with exact field order:
    // `type`, `signatureChainId`, `hyperliquidChain`, ...user_fields, `nonce|time`.
    let src_obj = action.as_object().ok_or_else(|| {
        HyperliquidError::validation("User-signed action payload must be a JSON object")
    })?;
    let action_type = src_obj.get("type").cloned().ok_or_else(|| {
        HyperliquidError::validation("User-signed action payload missing `type` field")
    })?;

    let mut full_map = Map::with_capacity(src_obj.len() + 3);
    full_map.insert("type".to_owned(), action_type);
    full_map.insert(
        "signatureChainId".to_owned(),
        Value::String(signature_chain_id),
    );
    full_map.insert(
        "hyperliquidChain".to_owned(),
        Value::String(if is_testnet { "Testnet" } else { "Mainnet" }.to_owned()),
    );
    for (k, v) in src_obj {
        if k != "type" {
            full_map.insert(k.clone(), v.clone());
        }
    }
    full_map.insert(nonce_field.to_owned(), Value::Number(nonce.into()));
    let full_action = Value::Object(full_map);

    // Sign outside the per-key lock.
    let (final_action, signature) = match &config.signer {
        ExchangeSigner::Single(wallet) => {
            let sig = sign_user_signed_action(wallet.as_ref(), &full_action, spec)?;
            let wire_action = match to_single_payload_action {
                Some(transform) => transform(&full_action),
                None => full_action,
            };
            (wire_action, sig)
        }
        ExchangeSigner::MultiSig {
            signers,
            multi_sig_user,
        } => {
            let transformed = to_multi_sig_payload_action.map(|t| t(&full_action));
            let (wrapper, outer_sig) = sign_multi_sig_user_signed(
                signers,
                multi_sig_user,
                &full_action,
                transformed.as_ref(),
                spec,
                is_testnet,
            )?;
            (wrapper, outer_sig)
        }
    };

    if opts.cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
        return Err(HyperliquidError::transport("Request aborted"));
    }

    if prepare_only {
        return Ok(ShellOutcome::Prepared(PreparedExchangeRequest {
            action: final_action,
            signature,
            nonce,
            vault_address: None,
            expires_after: None,
            signing_key: Some(key),
            is_testnet,
            poison_state: None,
        }));
    }

    let waited = reservation.wait_turn(opts.cancel.as_ref()).await?;
    if waited || !reservation.is_zero_hop() {
        assert_nonce_window(nonce, config.runtime.now_ms())?;
    }

    let envelope = build_exchange_envelope_value(final_action, &signature, nonce, None, None);

    let fut = config
        .transport
        .request(Endpoint::Exchange, &envelope, opts.cancel.clone());

    let response = dispatch_initiated_future(fut, || {
        reservation.on_dispatched();
    })
    .await?;

    reservation.release();

    assert_success_response(&response)?;
    Ok(ShellOutcome::Response(response))
}

/// Public crate-internal L1 execution entrypoint used by `actions` and `OrderBatcher`.
pub(crate) async fn execute_l1_action_raw(
    config: &ExchangeConfig,
    action: Value,
    cached_l1: Option<&CachedL1Action>,
    pre_serialized_json: Option<&str>,
    fixed_nonce: Option<u64>,
    opts: &ExchangeRequestOptions,
) -> Result<Value> {
    match execute_l1_core(
        config,
        action,
        cached_l1,
        pre_serialized_json,
        fixed_nonce,
        opts,
        false,
    )
    .await?
    {
        ShellOutcome::Response(v) => Ok(v),
        ShellOutcome::Prepared(_) => unreachable!(),
    }
}

// ============================================================================
// Capture Transport for `prepare_request`
// ============================================================================

struct CaptureState {
    invalid_attempts: Arc<AtomicUsize>,
    settled: AtomicBool,
    captured: Mutex<Option<PreparedExchangeRequest>>,
    signing_key: String,
    is_testnet: bool,
}

struct CaptureTransport {
    state: Arc<CaptureState>,
}

fn parse_captured_request(
    payload: &Value,
    signing_key: &str,
    is_testnet: bool,
    poison_state: Arc<AtomicUsize>,
) -> Option<PreparedExchangeRequest> {
    let obj = payload.as_object()?;
    let action = obj.get("action")?;
    if !action.is_object() {
        return None;
    }
    let sig_val = obj.get("signature")?;
    if !sig_val.is_object() {
        return None;
    }
    let signature: Signature = serde_json::from_value(sig_val.clone()).ok()?;
    let nonce = obj.get("nonce")?.as_u64()?;
    let vault_address = match obj.get("vaultAddress") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return None,
    };
    let expires_after = match obj.get("expiresAfter") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64()?),
    };
    Some(PreparedExchangeRequest {
        action: action.clone(),
        signature,
        nonce,
        vault_address,
        expires_after,
        signing_key: Some(signing_key.to_owned()),
        is_testnet,
        poison_state: Some(poison_state),
    })
}

/// Minimal valid typed response stub returned by [`CaptureTransport`] during `prepare_request`
/// so every typed `ExchangeClient` method (single-wallet or multi-sig) deserializes cleanly.
fn capture_stub_response(action: &Value) -> Value {
    let inner_type = action
        .as_object()
        .and_then(|a| {
            let t = a.get("type").and_then(Value::as_str)?;
            if t == "multiSig" {
                a.get("payload")?.get("action")?.get("type")?.as_str()
            } else {
                Some(t)
            }
        })
        .unwrap_or("default");

    match inner_type {
        "order" | "batchModify" => json!({
            "status": "ok",
            "response": { "type": "order", "data": { "statuses": [] } }
        }),
        "cancel" | "cancelByCloid" => json!({
            "status": "ok",
            "response": { "type": "cancel", "data": { "statuses": [] } }
        }),
        "twapOrder" => json!({
            "status": "ok",
            "response": { "type": "twapOrder", "data": { "status": { "running": { "twapId": 0 } } } }
        }),
        "twapCancel" => json!({
            "status": "ok",
            "response": { "type": "twapCancel", "data": { "status": "success" } }
        }),
        "trailingStop" => json!({
            "status": "ok",
            "response": { "type": "trailingStop", "data": { "oid": 0 } }
        }),
        "createSubAccount" => json!({
            "status": "ok",
            "response": {
                "type": "createSubAccount",
                "data": "0x0000000000000000000000000000000000000000"
            }
        }),
        "createVault" => json!({
            "status": "ok",
            "response": {
                "type": "createVault",
                "data": "0x0000000000000000000000000000000000000000"
            }
        }),
        _ => json!({ "status": "ok", "response": { "type": "default" } }),
    }
}

#[async_trait]
impl RequestTransport for CaptureTransport {
    fn is_testnet(&self) -> bool {
        self.state.is_testnet
    }

    async fn request(
        &self,
        endpoint: Endpoint,
        payload: &Value,
        _cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if endpoint != Endpoint::Exchange {
            self.state.invalid_attempts.fetch_add(1, Ordering::AcqRel);
            return Err(HyperliquidError::general(format!(
                "prepareRequest: the callback issued a request to the \"{}\" endpoint; only \"exchange\" requests can be prepared",
                endpoint.as_str()
            )));
        }
        if self.state.settled.load(Ordering::Acquire) {
            self.state.invalid_attempts.fetch_add(1, Ordering::AcqRel);
            return Err(HyperliquidError::general(
                "prepareRequest: request attempted after the prepare callback settled (un-awaited request leaked from the callback)",
            ));
        }

        let mut slot = self.state.captured.lock();
        if slot.is_some() {
            self.state.invalid_attempts.fetch_add(1, Ordering::AcqRel);
            return Err(HyperliquidError::general(
                "prepareRequest: the callback issued more than one request",
            ));
        }
        let Some(prepared) = parse_captured_request(
            payload,
            &self.state.signing_key,
            self.state.is_testnet,
            self.state.invalid_attempts.clone(),
        ) else {
            self.state.invalid_attempts.fetch_add(1, Ordering::AcqRel);
            return Err(HyperliquidError::general(
                "prepareRequest: the callback issued a malformed exchange request: expected an object with action/signature/nonce",
            ));
        };
        let stub = capture_stub_response(&prepared.action);
        *slot = Some(prepared);
        Ok(stub)
    }
}

struct SettleGuard(Arc<CaptureState>);

impl Drop for SettleGuard {
    fn drop(&mut self) {
        self.0.settled.store(true, Ordering::Release);
    }
}

// ============================================================================
// ExchangeClient (ALL 73 Methods)
// ============================================================================

/// Typed client for executing signed actions against the Hyperliquid Exchange API endpoint.
#[derive(Clone)]
pub struct ExchangeClient {
    config: ExchangeConfig,
    lazy_symbol_converter: Arc<tokio::sync::OnceCell<Arc<SymbolConverter>>>,
}

impl fmt::Debug for ExchangeClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExchangeClient")
            .field("config", &self.config)
            .finish()
    }
}

impl ExchangeClient {
    /// Construct a new `ExchangeClient`, validating signer and dispatch policy configuration.
    pub fn new(config: ExchangeConfig) -> Result<Self> {
        config.signer.validate()?;
        config.dispatch_policy.validate()?;
        Ok(Self {
            config,
            lazy_symbol_converter: Arc::new(tokio::sync::OnceCell::new()),
        })
    }

    /// Convenience constructor for a single-wallet `ExchangeClient` with default settings.
    #[inline]
    pub fn with_wallet(transport: Arc<dyn RequestTransport>, wallet: Arc<dyn Wallet>) -> Self {
        Self {
            config: ExchangeConfig::new(transport, ExchangeSigner::Single(wallet)),
            lazy_symbol_converter: Arc::new(tokio::sync::OnceCell::new()),
        }
    }

    /// Borrow the client's [`ExchangeConfig`].
    #[inline]
    pub fn config(&self) -> &ExchangeConfig {
        &self.config
    }

    /// Borrow the underlying request transport.
    #[inline]
    pub fn transport(&self) -> &Arc<dyn RequestTransport> {
        &self.config.transport
    }

    // ------------------------------------------------------------------------
    // Internal helpers
    // ------------------------------------------------------------------------

    async fn symbol_converter(&self) -> Result<Arc<SymbolConverter>> {
        if let Some(ref sc) = self.config.symbol_converter {
            return Ok(sc.clone());
        }
        let transport = self.config.transport.clone();
        let sc = self
            .lazy_symbol_converter
            .get_or_try_init(|| async move {
                let converter = SymbolConverter::create(transport, DexSelection::None).await?;
                Ok::<Arc<SymbolConverter>, HyperliquidError>(Arc::new(converter))
            })
            .await?;
        Ok(sc.clone())
    }

    async fn resolve_coin_to_asset_id(&self, coin: &str) -> Result<u64> {
        let converter = self.symbol_converter().await?;
        converter.get_asset_id(coin).ok_or_else(|| {
            HyperliquidError::general(format!(
                "Unknown coin: \"{coin}\". Expected a perp name (\"BTC\"), spot pair (\"HYPE/USDC\"), \
                 builder-dex asset (\"dex:ASSET\"), or outcome-market slug — or pass the raw asset ID instead."
            ))
        })
    }

    async fn resolve_order_params(&self, mut order: OrderParams) -> Result<OrderParams> {
        if let Some(coin) = order.coin.take() {
            order.a = self.resolve_coin_to_asset_id(&coin).await?;
        }
        Ok(order)
    }

    async fn post_l1<R: DeserializeOwned>(
        &self,
        action: Value,
        fixed_nonce: Option<u64>,
        opts: &ExchangeRequestOptions,
    ) -> Result<R> {
        let raw = execute_l1_action_raw(&self.config, action, None, None, fixed_nonce, opts).await?;
        Ok(serde_json::from_value(raw)?)
    }

    async fn post_user_signed<R: DeserializeOwned>(
        &self,
        action: Value,
        spec: &'static Eip712TypeSpec,
        to_single: Option<PayloadTransform>,
        to_multi_sig: Option<PayloadTransform>,
        opts: &ExchangeRequestOptions,
    ) -> Result<R> {
        let raw = match execute_user_signed_core(
            &self.config,
            action,
            spec,
            to_single,
            to_multi_sig,
            opts,
            false,
        )
        .await?
        {
            ShellOutcome::Response(v) => v,
            ShellOutcome::Prepared(_) => unreachable!(),
        };
        Ok(serde_json::from_value(raw)?)
    }

    // ========================================================================
    // Lifecycle, Prepared & Canonical Action Methods (6)
    // ========================================================================

    /// 1/73 `warmup`: warm up secp256k1 tables, L1 hashing, and sample order validation
    /// for in-process wallets (remote wallets are never asked to sign).
    pub async fn warmup(&self) -> Result<()> {
        let sample = OrderRequestParams {
            orders: vec![OrderParams {
                a: 0,
                coin: None,
                b: true,
                p: "30000".to_owned(),
                s: "0.001".to_owned(),
                r: false,
                t: OrderType::Limit { tif: Tif::Gtc },
                c: None,
            }],
            grouping: Some(OrderGrouping::Na),
            builder: None,
        };
        for _ in 0..WARMUP_VALIDATIONS {
            let _ = wire_order(&sample, false)?;
        }
        match &self.config.signer {
            ExchangeSigner::Single(w) => {
                let refs: [&dyn Wallet; 1] = [w.as_ref()];
                warmup_signing(&refs)
            }
            ExchangeSigner::MultiSig { signers, .. } => {
                let refs: Vec<&dyn Wallet> = signers.iter().map(|w| w.as_ref()).collect();
                warmup_signing(&refs)
            }
        }
    }

    /// 2/73 `prepare_request`: run `run` against a capture transport to build and sign one
    /// Exchange request without posting it.
    pub async fn prepare_request<F, Fut, T>(&self, run: F) -> Result<PreparedExchangeRequest>
    where
        F: FnOnce(ExchangeClient) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        self.config.signer.validate()?;
        let signing_key = self.config.signing_key()?;
        if needs_detached_check(self.config.dispatch_policy) {
            assert_detached_allowed(&signing_key, self.config.dispatch_policy)?;
        }

        let state = Arc::new(CaptureState {
            invalid_attempts: Arc::new(AtomicUsize::new(0)),
            settled: AtomicBool::new(false),
            captured: Mutex::new(None),
            signing_key,
            is_testnet: self.config.transport.is_testnet(),
        });

        let capture_transport: Arc<dyn RequestTransport> = Arc::new(CaptureTransport {
            state: state.clone(),
        });
        let mut capture_config = self.config.clone();
        capture_config.transport = capture_transport;

        let capture_client = ExchangeClient {
            config: capture_config,
            lazy_symbol_converter: self.lazy_symbol_converter.clone(),
        };

        {
            let _guard = SettleGuard(state.clone());
            let _ = run(capture_client).await?;
        }

        let captured = state.captured.lock().take();
        let Some(prepared) = captured else {
            return Err(HyperliquidError::general(
                "prepareRequest: the callback did not issue a request",
            ));
        };
        if state.invalid_attempts.load(Ordering::Acquire) > 0 {
            return Err(HyperliquidError::general(
                "prepareRequest: the callback issued more than one request",
            ));
        }
        Ok(prepared)
    }

    /// 3/73 `submit_prepared`: post a previously prepared Exchange payload as-is and validate response.
    pub async fn submit_prepared(
        &self,
        prepared: &PreparedExchangeRequest,
        cancel: impl Into<Option<CancellationToken>>,
    ) -> Result<Value> {
        if prepared.signing_key.is_some()
            && prepared.is_testnet != self.config.transport.is_testnet()
        {
            return Err(HyperliquidError::general(
                "submitPrepared: network mismatch; payload was prepared for a different network (mainnet vs testnet)",
            ));
        }
        if needs_detached_check(self.config.dispatch_policy) {
            let key = match &prepared.signing_key {
                Some(k) => k.clone(),
                None => self.config.signing_key()?,
            };
            assert_detached_allowed(&key, self.config.dispatch_policy)?;
        }
        if let Some(ref poison) = prepared.poison_state {
            if poison.load(Ordering::Acquire) > 0 {
                return Err(HyperliquidError::general(
                    "submitPrepared: the payload was poisoned by a request attempted after it was produced; discard it and prepare again",
                ));
            }
        }
        let wire = prepared.to_wire_value();
        let response = self
            .config
            .transport
            .request(Endpoint::Exchange, &wire, cancel.into())
            .await?;
        assert_success_response(&response)?;
        Ok(response)
    }

    /// Typed convenience wrapper around [`Self::submit_prepared`].
    pub async fn submit_prepared_typed<R: DeserializeOwned>(
        &self,
        prepared: &PreparedExchangeRequest,
        cancel: impl Into<Option<CancellationToken>>,
    ) -> Result<R> {
        let raw = self.submit_prepared(prepared, cancel).await?;
        Ok(serde_json::from_value(raw)?)
    }

    /// 4/73 `sign`: allocate a nonce and sign an immutable [`CanonicalAction`] without posting it.
    pub async fn sign(
        &self,
        action: &CanonicalAction,
        opts: impl Into<Option<ExchangeRequestOptions>>,
    ) -> Result<SignedAction> {
        sign_action(&self.config, action, opts).await
    }

    /// 5/73 `submit`: post a [`SignedAction`] without re-signing (enforcing network and policy checks).
    pub async fn submit(
        &self,
        signed: &SignedAction,
        cancel: impl Into<Option<CancellationToken>>,
    ) -> Result<Value> {
        submit_action(&self.config, signed, cancel).await
    }

    /// Typed convenience wrapper around [`Self::submit`].
    pub async fn submit_typed<R: DeserializeOwned>(
        &self,
        signed: &SignedAction,
        cancel: impl Into<Option<CancellationToken>>,
    ) -> Result<R> {
        submit_action_typed(&self.config, signed, cancel).await
    }

    /// 6/73 `execute`: execute a reusable immutable [`CanonicalAction`] through the coordinated shell.
    pub async fn execute(
        &self,
        action: &CanonicalAction,
        opts: impl Into<Option<ExchangeRequestOptions>>,
    ) -> Result<Value> {
        execute_action(&self.config, action, opts).await
    }

    /// Typed convenience wrapper around [`Self::execute`].
    pub async fn execute_typed<R: DeserializeOwned>(
        &self,
        action: &CanonicalAction,
        opts: impl Into<Option<ExchangeRequestOptions>>,
    ) -> Result<R> {
        execute_action_typed(&self.config, action, opts).await
    }

    // ========================================================================
    // User-Signed Methods (20 = 17 unique + 3 aliases)
    // ========================================================================

    /// 7/73 `approveAgent` (EIP-712 User-Signed).
    pub async fn approve_agent(&self, params: ApproveAgentParams) -> Result<DefaultResponse> {
        self.approve_agent_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn approve_agent_with_options(
        &self,
        params: ApproveAgentParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let (action, is_unnamed) =
            wire_approve_agent(&params, self.config.runtime.now_ms(), opts.skip_validation)?;
        let transform = if is_unnamed {
            Some(omit_agent_name_transform as PayloadTransform)
        } else {
            None
        };
        self.post_user_signed(action, &eip712_specs::APPROVE_AGENT, transform, transform, &opts)
            .await
    }

    /// 8/73 `approveBuilderFee` (EIP-712 User-Signed).
    pub async fn approve_builder_fee(
        &self,
        params: ApproveBuilderFeeParams,
    ) -> Result<DefaultResponse> {
        self.approve_builder_fee_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn approve_builder_fee_with_options(
        &self,
        params: ApproveBuilderFeeParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_approve_builder_fee(&params, opts.skip_validation)?;
        self.post_user_signed(action, &eip712_specs::APPROVE_BUILDER_FEE, None, None, &opts)
            .await
    }

    /// 9/73 `cDeposit` (EIP-712 User-Signed).
    pub async fn c_deposit(&self, params: CDepositParams) -> Result<DefaultResponse> {
        self.c_deposit_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn c_deposit_with_options(
        &self,
        params: CDepositParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_c_deposit(&params, opts.skip_validation)?;
        self.post_user_signed(action, &eip712_specs::C_DEPOSIT, None, None, &opts)
            .await
    }

    /// 10/73 `stakingDeposit` — alias of [`Self::c_deposit`].
    pub async fn staking_deposit(&self, params: StakingDepositParams) -> Result<DefaultResponse> {
        self.c_deposit(params).await
    }

    pub async fn staking_deposit_with_options(
        &self,
        params: StakingDepositParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        self.c_deposit_with_options(params, opts).await
    }

    /// 11/73 `convertToMultiSigUser` (EIP-712 User-Signed).
    pub async fn convert_to_multi_sig_user(
        &self,
        params: ConvertToMultiSigUserParams,
    ) -> Result<DefaultResponse> {
        self.convert_to_multi_sig_user_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn convert_to_multi_sig_user_with_options(
        &self,
        params: ConvertToMultiSigUserParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_convert_to_multi_sig_user(&params, opts.skip_validation)?;
        self.post_user_signed(
            action,
            &eip712_specs::CONVERT_TO_MULTI_SIG_USER,
            None,
            None,
            &opts,
        )
        .await
    }

    /// 12/73 `cWithdraw` (EIP-712 User-Signed).
    pub async fn c_withdraw(&self, params: CWithdrawParams) -> Result<DefaultResponse> {
        self.c_withdraw_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn c_withdraw_with_options(
        &self,
        params: CWithdrawParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_c_withdraw(&params, opts.skip_validation)?;
        self.post_user_signed(action, &eip712_specs::C_WITHDRAW, None, None, &opts)
            .await
    }

    /// 13/73 `stakingWithdraw` — alias of [`Self::c_withdraw`].
    pub async fn staking_withdraw(
        &self,
        params: StakingWithdrawParams,
    ) -> Result<DefaultResponse> {
        self.c_withdraw(params).await
    }

    pub async fn staking_withdraw_with_options(
        &self,
        params: StakingWithdrawParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        self.c_withdraw_with_options(params, opts).await
    }

    /// 14/73 `linkStakingUser` (EIP-712 User-Signed).
    pub async fn link_staking_user(
        &self,
        params: LinkStakingUserParams,
    ) -> Result<DefaultResponse> {
        self.link_staking_user_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn link_staking_user_with_options(
        &self,
        params: LinkStakingUserParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_link_staking_user(&params, opts.skip_validation)?;
        self.post_user_signed(action, &eip712_specs::LINK_STAKING_USER, None, None, &opts)
            .await
    }

    /// 15/73 `sendAsset` (EIP-712 User-Signed).
    pub async fn send_asset(&self, params: SendAssetParams) -> Result<DefaultResponse> {
        self.send_asset_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn send_asset_with_options(
        &self,
        params: SendAssetParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_send_asset(&params, opts.skip_validation)?;
        self.post_user_signed(action, &eip712_specs::SEND_ASSET, None, None, &opts)
            .await
    }

    /// 16/73 `sendToEvmWithData` (EIP-712 User-Signed).
    pub async fn send_to_evm_with_data(
        &self,
        params: SendToEvmWithDataParams,
    ) -> Result<DefaultResponse> {
        self.send_to_evm_with_data_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn send_to_evm_with_data_with_options(
        &self,
        params: SendToEvmWithDataParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_send_to_evm_with_data(&params, opts.skip_validation)?;
        self.post_user_signed(
            action,
            &eip712_specs::SEND_TO_EVM_WITH_DATA,
            None,
            None,
            &opts,
        )
        .await
    }

    /// 17/73 `spotSend` (EIP-712 User-Signed, uses `time`).
    pub async fn spot_send(&self, params: SpotSendParams) -> Result<DefaultResponse> {
        self.spot_send_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn spot_send_with_options(
        &self,
        params: SpotSendParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_spot_send(&params, opts.skip_validation)?;
        self.post_user_signed(action, &eip712_specs::SPOT_SEND, None, None, &opts)
            .await
    }

    /// 18/73 `stakingLinkDisableTradingUser` (EIP-712 User-Signed).
    pub async fn staking_link_disable_trading_user(
        &self,
        params: StakingLinkDisableTradingUserParams,
    ) -> Result<DefaultResponse> {
        self.staking_link_disable_trading_user_with_options(
            params,
            ExchangeRequestOptions::default(),
        )
        .await
    }

    pub async fn staking_link_disable_trading_user_with_options(
        &self,
        params: StakingLinkDisableTradingUserParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_staking_link_disable_trading_user(&params, opts.skip_validation)?;
        self.post_user_signed(
            action,
            &eip712_specs::STAKING_LINK_DISABLE_TRADING_USER,
            None,
            None,
            &opts,
        )
        .await
    }

    /// 19/73 `tokenDelegate` (EIP-712 User-Signed).
    pub async fn token_delegate(&self, params: TokenDelegateParams) -> Result<DefaultResponse> {
        self.token_delegate_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn token_delegate_with_options(
        &self,
        params: TokenDelegateParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_token_delegate(&params, opts.skip_validation)?;
        self.post_user_signed(action, &eip712_specs::TOKEN_DELEGATE, None, None, &opts)
            .await
    }

    /// 20/73 `usdClassTransfer` (EIP-712 User-Signed).
    pub async fn usd_class_transfer(
        &self,
        params: UsdClassTransferParams,
    ) -> Result<DefaultResponse> {
        self.usd_class_transfer_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn usd_class_transfer_with_options(
        &self,
        params: UsdClassTransferParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_usd_class_transfer(&params, opts.skip_validation)?;
        self.post_user_signed(action, &eip712_specs::USD_CLASS_TRANSFER, None, None, &opts)
            .await
    }

    /// 21/73 `usdSend` (EIP-712 User-Signed, uses `time`).
    pub async fn usd_send(&self, params: UsdSendParams) -> Result<DefaultResponse> {
        self.usd_send_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn usd_send_with_options(
        &self,
        params: UsdSendParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_usd_send(&params, opts.skip_validation)?;
        self.post_user_signed(action, &eip712_specs::USD_SEND, None, None, &opts)
            .await
    }

    /// 22/73 `userDexAbstraction` (EIP-712 User-Signed).
    pub async fn user_dex_abstraction(
        &self,
        params: UserDexAbstractionParams,
    ) -> Result<DefaultResponse> {
        self.user_dex_abstraction_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn user_dex_abstraction_with_options(
        &self,
        params: UserDexAbstractionParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_user_dex_abstraction(&params, opts.skip_validation)?;
        self.post_user_signed(
            action,
            &eip712_specs::USER_DEX_ABSTRACTION,
            None,
            None,
            &opts,
        )
        .await
    }

    /// 23/73 `userPortfolioMargin` (EIP-712 User-Signed).
    pub async fn user_portfolio_margin(
        &self,
        params: UserPortfolioMarginParams,
    ) -> Result<DefaultResponse> {
        self.user_portfolio_margin_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn user_portfolio_margin_with_options(
        &self,
        params: UserPortfolioMarginParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_user_portfolio_margin(&params, opts.skip_validation)?;
        self.post_user_signed(
            action,
            &eip712_specs::USER_PORTFOLIO_MARGIN,
            None,
            None,
            &opts,
        )
        .await
    }

    /// 24/73 `userSetAbstraction` (EIP-712 User-Signed; maps to `"i"/"u"/"p"` in multi-sig payload).
    pub async fn user_set_abstraction(
        &self,
        params: UserSetAbstractionParams,
    ) -> Result<DefaultResponse> {
        self.user_set_abstraction_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn user_set_abstraction_with_options(
        &self,
        params: UserSetAbstractionParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_user_set_abstraction(&params, opts.skip_validation)?;
        self.post_user_signed(
            action,
            &eip712_specs::USER_SET_ABSTRACTION,
            None,
            Some(user_set_abstraction_multisig_transform),
            &opts,
        )
        .await
    }

    /// 25/73 `withdraw3` (EIP-712 User-Signed, uses `time`).
    pub async fn withdraw3(&self, params: Withdraw3Params) -> Result<DefaultResponse> {
        self.withdraw3_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn withdraw3_with_options(
        &self,
        params: Withdraw3Params,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_withdraw3(&params, opts.skip_validation)?;
        self.post_user_signed(action, &eip712_specs::WITHDRAW3, None, None, &opts)
            .await
    }

    /// 26/73 `withdraw` — alias of [`Self::withdraw3`].
    pub async fn withdraw(&self, params: WithdrawParams) -> Result<DefaultResponse> {
        self.withdraw3(params).await
    }

    pub async fn withdraw_with_options(
        &self,
        params: WithdrawParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        self.withdraw3_with_options(params, opts).await
    }

    // ========================================================================
    // L1-Signed Methods (47 = 45 unique + 2 aliases; 11 resolve `coin`)
    // ========================================================================

    /// 27/73 `activateOutcomeDeployer` (L1).
    pub async fn activate_outcome_deployer(
        &self,
        params: ActivateOutcomeDeployerAction,
    ) -> Result<DefaultResponse> {
        self.activate_outcome_deployer_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn activate_outcome_deployer_with_options(
        &self,
        params: ActivateOutcomeDeployerAction,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_activate_outcome_deployer(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 28/73 `agentEnableDexAbstraction` (L1).
    pub async fn agent_enable_dex_abstraction(&self) -> Result<DefaultResponse> {
        self.agent_enable_dex_abstraction_with_options(ExchangeRequestOptions::default())
            .await
    }

    pub async fn agent_enable_dex_abstraction_with_options(
        &self,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_agent_enable_dex_abstraction();
        self.post_l1(action, None, &opts).await
    }

    /// 29/73 `agentSendAsset` (L1; injects allocated `nonce` into `action.nonce`).
    pub async fn agent_send_asset(&self, params: AgentSendAssetParams) -> Result<DefaultResponse> {
        self.agent_send_asset_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn agent_send_asset_with_options(
        &self,
        params: AgentSendAssetParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_agent_send_asset(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 30/73 `agentSetAbstraction` (L1).
    pub async fn agent_set_abstraction(
        &self,
        params: AgentSetAbstractionParams,
    ) -> Result<DefaultResponse> {
        self.agent_set_abstraction_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn agent_set_abstraction_with_options(
        &self,
        params: AgentSetAbstractionParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_agent_set_abstraction(&params);
        self.post_l1(action, None, &opts).await
    }

    /// 31/73 `authorizeAqav2Role` (L1).
    pub async fn authorize_aqav2_role(
        &self,
        params: AuthorizeAqav2RoleParams,
    ) -> Result<DefaultResponse> {
        self.authorize_aqav2_role_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn authorize_aqav2_role_with_options(
        &self,
        params: AuthorizeAqav2RoleParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_authorize_aqav2_role(&params);
        self.post_l1(action, None, &opts).await
    }

    /// 32/73 `batchModify` (L1, `[coin]`-resolving).
    pub async fn batch_modify(&self, params: BatchModifyParams) -> Result<OrderResponse> {
        self.batch_modify_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn batch_modify_with_options(
        &self,
        mut params: BatchModifyParams,
        opts: ExchangeRequestOptions,
    ) -> Result<OrderResponse> {
        if params.modifies.iter().any(|m| m.order.coin.is_some()) {
            for item in &mut params.modifies {
                if let Some(coin) = item.order.coin.take() {
                    item.order.a = self.resolve_coin_to_asset_id(&coin).await?;
                }
            }
        }
        let action = wire_batch_modify(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 33/73 `borrowLend` (L1).
    pub async fn borrow_lend(&self, params: BorrowLendParams) -> Result<DefaultResponse> {
        self.borrow_lend_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn borrow_lend_with_options(
        &self,
        params: BorrowLendParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_borrow_lend(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 34/73 `cancel` (L1, `[coin]`-resolving).
    pub async fn cancel(&self, params: CancelParams) -> Result<CancelResponse> {
        self.cancel_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn cancel_with_options(
        &self,
        mut params: CancelParams,
        opts: ExchangeRequestOptions,
    ) -> Result<CancelResponse> {
        if params.cancels.iter().any(|c| c.coin.is_some()) {
            for item in &mut params.cancels {
                if let Some(coin) = item.coin.take() {
                    item.a = self.resolve_coin_to_asset_id(&coin).await?;
                }
            }
        }
        let action = wire_cancel(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 35/73 `cancelByCloid` (L1, `[coin]`-resolving).
    pub async fn cancel_by_cloid(&self, params: CancelByCloidParams) -> Result<CancelResponse> {
        self.cancel_by_cloid_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn cancel_by_cloid_with_options(
        &self,
        mut params: CancelByCloidParams,
        opts: ExchangeRequestOptions,
    ) -> Result<CancelResponse> {
        if params.cancels.iter().any(|c| c.coin.is_some()) {
            for item in &mut params.cancels {
                if let Some(coin) = item.coin.take() {
                    item.asset = self.resolve_coin_to_asset_id(&coin).await?;
                }
            }
        }
        let action = wire_cancel_by_cloid(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 36/73 `cDeposit2` (L1).
    pub async fn c_deposit2(&self, params: CDeposit2Params) -> Result<DefaultResponse> {
        self.c_deposit2_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn c_deposit2_with_options(
        &self,
        params: CDeposit2Params,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_c_deposit2(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 37/73 `claimRewards` (L1).
    pub async fn claim_rewards(&self) -> Result<DefaultResponse> {
        self.claim_rewards_with_options(ExchangeRequestOptions::default())
            .await
    }

    pub async fn claim_rewards_with_options(
        &self,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_claim_rewards();
        self.post_l1(action, None, &opts).await
    }

    /// 38/73 `createSubAccount` (L1).
    pub async fn create_sub_account(
        &self,
        params: CreateSubAccountParams,
    ) -> Result<CreateSubAccountResponse> {
        self.create_sub_account_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn create_sub_account_with_options(
        &self,
        params: CreateSubAccountParams,
        opts: ExchangeRequestOptions,
    ) -> Result<CreateSubAccountResponse> {
        let action = wire_create_sub_account(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 39/73 `createVault` (L1; injects allocated `nonce` into `action.nonce`).
    pub async fn create_vault(&self, params: CreateVaultParams) -> Result<CreateVaultResponse> {
        self.create_vault_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn create_vault_with_options(
        &self,
        params: CreateVaultParams,
        opts: ExchangeRequestOptions,
    ) -> Result<CreateVaultResponse> {
        let action = wire_create_vault(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 40/73 `cSignerAction` (L1, `"type": "CSignerAction"`).
    pub async fn c_signer_action(&self, params: CSignerAction) -> Result<DefaultResponse> {
        self.c_signer_action_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn c_signer_action_with_options(
        &self,
        params: CSignerAction,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_c_signer_action(params);
        self.post_l1(action, None, &opts).await
    }

    /// 41/73 `validatorSignerAction` — alias of [`Self::c_signer_action`].
    pub async fn validator_signer_action(
        &self,
        params: ValidatorSignerAction,
    ) -> Result<DefaultResponse> {
        self.c_signer_action(params).await
    }

    pub async fn validator_signer_action_with_options(
        &self,
        params: ValidatorSignerAction,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        self.c_signer_action_with_options(params, opts).await
    }

    /// 42/73 `cValidatorAction` (L1, `"type": "CValidatorAction"`).
    pub async fn c_validator_action(&self, params: CValidatorAction) -> Result<DefaultResponse> {
        self.c_validator_action_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn c_validator_action_with_options(
        &self,
        params: CValidatorAction,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_c_validator_action(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 43/73 `validatorAction` — alias of [`Self::c_validator_action`].
    pub async fn validator_action(&self, params: ValidatorAction) -> Result<DefaultResponse> {
        self.c_validator_action(params).await
    }

    pub async fn validator_action_with_options(
        &self,
        params: ValidatorAction,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        self.c_validator_action_with_options(params, opts).await
    }

    /// 44/73 `evmUserModify` (L1).
    pub async fn evm_user_modify(&self, params: EvmUserModifyParams) -> Result<DefaultResponse> {
        self.evm_user_modify_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn evm_user_modify_with_options(
        &self,
        params: EvmUserModifyParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_evm_user_modify(&params);
        self.post_l1(action, None, &opts).await
    }

    /// 45/73 `finalizeEvmContract` (L1).
    pub async fn finalize_evm_contract(
        &self,
        params: FinalizeEvmContractParams,
    ) -> Result<DefaultResponse> {
        self.finalize_evm_contract_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn finalize_evm_contract_with_options(
        &self,
        params: FinalizeEvmContractParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_finalize_evm_contract(&params);
        self.post_l1(action, None, &opts).await
    }

    /// 46/73 `gossipPriorityBid` (L1).
    pub async fn gossip_priority_bid(
        &self,
        params: GossipPriorityBidParams,
    ) -> Result<DefaultResponse> {
        self.gossip_priority_bid_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn gossip_priority_bid_with_options(
        &self,
        params: GossipPriorityBidParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_gossip_priority_bid(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 47/73 `hip3LiquidatorTransfer` (L1).
    pub async fn hip3_liquidator_transfer(
        &self,
        params: Hip3LiquidatorTransferParams,
    ) -> Result<DefaultResponse> {
        self.hip3_liquidator_transfer_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn hip3_liquidator_transfer_with_options(
        &self,
        params: Hip3LiquidatorTransferParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_hip3_liquidator_transfer(&params);
        self.post_l1(action, None, &opts).await
    }

    /// 48/73 `modify` (L1, `[coin]`-resolving).
    pub async fn modify(&self, params: ModifyParams) -> Result<DefaultResponse> {
        self.modify_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn modify_with_options(
        &self,
        mut params: ModifyParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        if params.order.coin.is_some() {
            params.order = self.resolve_order_params(params.order).await?;
        }
        let action = wire_modify(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 49/73 `noop` (L1; uses explicit `params.nonce` instead of `NonceManager`).
    pub async fn noop(&self, params: NoopParams) -> Result<DefaultResponse> {
        self.noop_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn noop_with_options(
        &self,
        params: NoopParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_noop();
        self.post_l1(action, Some(params.nonce), &opts).await
    }

    /// 50/73 `order` (L1, `[coin]`-resolving).
    pub async fn order(&self, params: OrderRequestParams) -> Result<OrderResponse> {
        self.order_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn order_with_options(
        &self,
        mut params: OrderRequestParams,
        opts: ExchangeRequestOptions,
    ) -> Result<OrderResponse> {
        if params.orders.iter().any(|o| o.coin.is_some()) {
            for o in &mut params.orders {
                if let Some(coin) = o.coin.take() {
                    o.a = self.resolve_coin_to_asset_id(&coin).await?;
                }
            }
        }
        let action = wire_order(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 51/73 `outcomeDeploy` (L1).
    pub async fn outcome_deploy(&self, params: OutcomeDeployParams) -> Result<DefaultResponse> {
        self.outcome_deploy_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn outcome_deploy_with_options(
        &self,
        params: OutcomeDeployParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_outcome_deploy(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 52/73 `perpDeploy` (L1).
    pub async fn perp_deploy(&self, params: PerpDeployAction) -> Result<DefaultResponse> {
        self.perp_deploy_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn perp_deploy_with_options(
        &self,
        params: PerpDeployAction,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_perp_deploy(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 53/73 `registerReferrer` (L1).
    pub async fn register_referrer(
        &self,
        params: RegisterReferrerParams,
    ) -> Result<DefaultResponse> {
        self.register_referrer_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn register_referrer_with_options(
        &self,
        params: RegisterReferrerParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_register_referrer(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 54/73 `reserveRequestWeight` (L1).
    pub async fn reserve_request_weight(
        &self,
        params: ReserveRequestWeightParams,
    ) -> Result<DefaultResponse> {
        self.reserve_request_weight_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn reserve_request_weight_with_options(
        &self,
        params: ReserveRequestWeightParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_reserve_request_weight(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 55/73 `scheduleCancel` (L1; enforces `time >= now + 5_000` even under `skip_validation`).
    pub async fn schedule_cancel(&self, params: ScheduleCancelParams) -> Result<DefaultResponse> {
        self.schedule_cancel_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn schedule_cancel_with_options(
        &self,
        params: ScheduleCancelParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_schedule_cancel(&params, self.config.runtime.now_ms())?;
        self.post_l1(action, None, &opts).await
    }

    /// 56/73 `setDisplayName` (L1).
    pub async fn set_display_name(&self, params: SetDisplayNameParams) -> Result<DefaultResponse> {
        self.set_display_name_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn set_display_name_with_options(
        &self,
        params: SetDisplayNameParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_set_display_name(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 57/73 `setReferrer` (L1).
    pub async fn set_referrer(&self, params: SetReferrerParams) -> Result<DefaultResponse> {
        self.set_referrer_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn set_referrer_with_options(
        &self,
        params: SetReferrerParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_set_referrer(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 58/73 `spotDeploy` (L1).
    pub async fn spot_deploy(&self, params: SpotDeployAction) -> Result<DefaultResponse> {
        self.spot_deploy_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn spot_deploy_with_options(
        &self,
        params: SpotDeployAction,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_spot_deploy(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 59/73 `spotUser` (L1).
    pub async fn spot_user(&self, params: SpotUserParams) -> Result<DefaultResponse> {
        self.spot_user_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn spot_user_with_options(
        &self,
        params: SpotUserParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_spot_user(&params);
        self.post_l1(action, None, &opts).await
    }

    /// 60/73 `subAccountModify` (L1).
    pub async fn sub_account_modify(
        &self,
        params: SubAccountModifyParams,
    ) -> Result<DefaultResponse> {
        self.sub_account_modify_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn sub_account_modify_with_options(
        &self,
        params: SubAccountModifyParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_sub_account_modify(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 61/73 `subAccountSpotTransfer` (L1).
    pub async fn sub_account_spot_transfer(
        &self,
        params: SubAccountSpotTransferParams,
    ) -> Result<DefaultResponse> {
        self.sub_account_spot_transfer_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn sub_account_spot_transfer_with_options(
        &self,
        params: SubAccountSpotTransferParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_sub_account_spot_transfer(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 62/73 `subAccountTransfer` (L1).
    pub async fn sub_account_transfer(
        &self,
        params: SubAccountTransferParams,
    ) -> Result<DefaultResponse> {
        self.sub_account_transfer_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn sub_account_transfer_with_options(
        &self,
        params: SubAccountTransferParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_sub_account_transfer(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 63/73 `topUpIsolatedOnlyMargin` (L1, `[coin]`-resolving).
    pub async fn top_up_isolated_only_margin(
        &self,
        params: TopUpIsolatedOnlyMarginParams,
    ) -> Result<DefaultResponse> {
        self.top_up_isolated_only_margin_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn top_up_isolated_only_margin_with_options(
        &self,
        mut params: TopUpIsolatedOnlyMarginParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        if let Some(coin) = params.coin.take() {
            params.asset = self.resolve_coin_to_asset_id(&coin).await?;
        }
        let action = wire_top_up_isolated_only_margin(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 64/73 `trailingStop` (L1, `[coin]`-resolving).
    pub async fn trailing_stop(
        &self,
        params: TrailingStopParams,
    ) -> Result<TrailingStopResponse> {
        self.trailing_stop_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn trailing_stop_with_options(
        &self,
        mut params: TrailingStopParams,
        opts: ExchangeRequestOptions,
    ) -> Result<TrailingStopResponse> {
        if let Some(coin) = params.coin.take() {
            params.asset = self.resolve_coin_to_asset_id(&coin).await?;
        }
        let action = wire_trailing_stop(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 65/73 `twapCancel` (L1, `[coin]`-resolving).
    pub async fn twap_cancel(&self, params: TwapCancelParams) -> Result<TwapCancelResponse> {
        self.twap_cancel_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn twap_cancel_with_options(
        &self,
        mut params: TwapCancelParams,
        opts: ExchangeRequestOptions,
    ) -> Result<TwapCancelResponse> {
        if let Some(coin) = params.coin.take() {
            params.a = self.resolve_coin_to_asset_id(&coin).await?;
        }
        let action = wire_twap_cancel(&params)?;
        self.post_l1(action, None, &opts).await
    }

    /// 66/73 `twapOrder` (L1, `[coin]`-resolving).
    pub async fn twap_order(&self, params: TwapOrderParams) -> Result<TwapOrderResponse> {
        self.twap_order_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn twap_order_with_options(
        &self,
        mut params: TwapOrderParams,
        opts: ExchangeRequestOptions,
    ) -> Result<TwapOrderResponse> {
        if let Some(coin) = params.twap.coin.take() {
            params.twap.a = self.resolve_coin_to_asset_id(&coin).await?;
        }
        let action = wire_twap_order(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 67/73 `updateIsolatedMargin` (L1, `[coin]`-resolving).
    pub async fn update_isolated_margin(
        &self,
        params: UpdateIsolatedMarginParams,
    ) -> Result<DefaultResponse> {
        self.update_isolated_margin_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn update_isolated_margin_with_options(
        &self,
        mut params: UpdateIsolatedMarginParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        if let Some(coin) = params.coin.take() {
            params.asset = self.resolve_coin_to_asset_id(&coin).await?;
        }
        let action = wire_update_isolated_margin(&params)?;
        self.post_l1(action, None, &opts).await
    }

    /// 68/73 `updateLeverage` (L1, `[coin]`-resolving).
    pub async fn update_leverage(&self, params: UpdateLeverageParams) -> Result<DefaultResponse> {
        self.update_leverage_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn update_leverage_with_options(
        &self,
        mut params: UpdateLeverageParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        if let Some(coin) = params.coin.take() {
            params.asset = self.resolve_coin_to_asset_id(&coin).await?;
        }
        let action = wire_update_leverage(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 69/73 `userOutcome` (L1).
    pub async fn user_outcome(&self, params: UserOutcomeAction) -> Result<DefaultResponse> {
        self.user_outcome_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn user_outcome_with_options(
        &self,
        params: UserOutcomeAction,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_user_outcome(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 70/73 `validatorL1Stream` (L1).
    pub async fn validator_l1_stream(
        &self,
        params: ValidatorL1StreamParams,
    ) -> Result<DefaultResponse> {
        self.validator_l1_stream_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn validator_l1_stream_with_options(
        &self,
        params: ValidatorL1StreamParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_validator_l1_stream(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 71/73 `vaultDistribute` (L1).
    pub async fn vault_distribute(
        &self,
        params: VaultDistributeParams,
    ) -> Result<DefaultResponse> {
        self.vault_distribute_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn vault_distribute_with_options(
        &self,
        params: VaultDistributeParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_vault_distribute(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 72/73 `vaultModify` (L1).
    pub async fn vault_modify(&self, params: VaultModifyParams) -> Result<DefaultResponse> {
        self.vault_modify_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn vault_modify_with_options(
        &self,
        params: VaultModifyParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_vault_modify(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }

    /// 73/73 `vaultTransfer` (L1).
    pub async fn vault_transfer(&self, params: VaultTransferParams) -> Result<DefaultResponse> {
        self.vault_transfer_with_options(params, ExchangeRequestOptions::default())
            .await
    }

    pub async fn vault_transfer_with_options(
        &self,
        params: VaultTransferParams,
        opts: ExchangeRequestOptions,
    ) -> Result<DefaultResponse> {
        let action = wire_vault_transfer(&params, opts.skip_validation)?;
        self.post_l1(action, None, &opts).await
    }
}
