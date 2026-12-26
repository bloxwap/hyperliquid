//! Comprehensive parity test suite covering:
//! - All 17 unique User-Signed EIP-712 type specifications
//! - All 73 `ExchangeClient` methods (20 User-Signed, 47 L1-Signed, 6 Lifecycle/Prepared/Canonical)
//! - All 67 `actions::build_*` builders + 3-stage `sign_action`/`submit_action`/`execute_action`
//! - All 11 `[coin]` symbol-resolving methods
//! - Single-wallet & Multi-sig signing, wire key order, and special transforms
//! - Concurrent `Ordered` vs `Bounded` dispatch coordination
//! - `OrderBatcher` partitioning, 1000-order burst + aborts, partial error unwrapping, `flush`, `close`.

use async_trait::async_trait;
use futures_util::future::join_all;
use hyperliquid::actions::*;
use hyperliquid::api::exchange::*;
use hyperliquid::errors::{HyperliquidError, Result};
use hyperliquid::signing::{
    validate_user_signed_spec, NonceManager, PrivateKeyWallet, Wallet,
};
use hyperliquid::transport::{Endpoint, FakeRuntime, RequestTransport};
use hyperliquid::types::{OidOrCloid, Signature};
use hyperliquid::utils::SymbolConverter;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

// ============================================================================
// Deterministic Test Wallets & Mock Transports
// ============================================================================

const TEST_KEY_1: &str = "0x0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";
const TEST_KEY_2: &str = "0x201f1e1d1c1b1a191817161514131211100f0e0d0c0b0a090807060504030201";
const ADDR_A: &str = "0xAbCdEf0123456789aBcDeF0123456789AbCdEf01";
const ADDR_A_LOWER: &str = "0xabcdef0123456789abcdef0123456789abcdef01";
const ADDR_B: &str = "0x1111111111111111111111111111111111111111";
const ADDR_C: &str = "0x2222222222222222222222222222222222222222";
const CLOID_UPPER: &str = "0x000000000000000000000000000000AB";
const CLOID_LOWER: &str = "0x000000000000000000000000000000ab";

/// Create a unique deterministic `PrivateKeyWallet` per test case so parallel tests never share
/// global dispatch lanes.
fn unique_wallet(seed: u64) -> Arc<PrivateKeyWallet> {
    let mut key = [0u8; 32];
    key[0..8].copy_from_slice(&seed.to_be_bytes());
    key[31] = 0x7f;
    Arc::new(PrivateKeyWallet::from_bytes(&key).expect("valid secp256k1 scalar"))
}

fn sample_order_params(a: u64) -> OrderParams {
    OrderParams {
        a,
        coin: None,
        b: true,
        p: "30000.00".to_owned(),
        s: "0.100".to_owned(),
        r: false,
        t: OrderType::Limit { tif: Tif::Gtc },
        c: Some(CLOID_UPPER.to_owned()),
    }
}

fn sample_order_wire(a: u64, tif: Tif, reduce_only: bool) -> OrderWire {
    OrderWire {
        a,
        b: true,
        p: "30000".to_owned(),
        s: "0.1".to_owned(),
        r: reduce_only,
        t: OrderType::Limit { tif },
        c: None,
    }
}

fn sample_symbol_converter() -> Arc<SymbolConverter> {
    let meta = json!({
        "universe": [
            { "name": "BTC", "szDecimals": 5 },
            { "name": "ETH", "szDecimals": 4 }
        ]
    });
    let spot_meta = json!({
        "tokens": [
            { "index": 0, "name": "USDC", "szDecimals": 8 },
            { "index": 1, "name": "HYPE", "szDecimals": 2 }
        ],
        "universe": [
            { "name": "@107", "index": 107, "tokens": [1, 0] }
        ]
    });
    let all_perp_metas = json!([
        meta,
        { "universe": [{ "name": "test:ABC", "szDecimals": 2 }] }
    ]);
    let perp_dexs = json!([
        null,
        { "name": "test" }
    ]);
    Arc::new(
        SymbolConverter::from_raw_metadata(
            &meta,
            &spot_meta,
            None,
            Some((&all_perp_metas, &perp_dexs)),
        )
        .expect("valid metadata"),
    )
}

#[derive(Clone)]
struct RecordedCall {
    endpoint: Endpoint,
    payload: Value,
    raw_json: Option<String>,
}

/// Recording mock transport returning appropriate Hyperliquid response envelopes per action type.
struct MockExchangeTransport {
    is_testnet: bool,
    calls: Mutex<Vec<RecordedCall>>,
    custom_response: Mutex<Option<Box<dyn Fn(&Value) -> Result<Value> + Send + Sync>>>,
    raw_json_hits: AtomicUsize,
}

impl MockExchangeTransport {
    fn new(is_testnet: bool) -> Arc<Self> {
        Arc::new(Self {
            is_testnet,
            calls: Mutex::new(Vec::new()),
            custom_response: Mutex::new(None),
            raw_json_hits: AtomicUsize::new(0),
        })
    }

    fn with_handler<F>(is_testnet: bool, handler: F) -> Arc<Self>
    where
        F: Fn(&Value) -> Result<Value> + Send + Sync + 'static,
    {
        Arc::new(Self {
            is_testnet,
            calls: Mutex::new(Vec::new()),
            custom_response: Mutex::new(Some(Box::new(handler))),
            raw_json_hits: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().clone()
    }

    fn last_payload(&self) -> Value {
        self.calls
            .lock()
            .last()
            .expect("at least one call recorded")
            .payload
            .clone()
    }

    fn default_ok_response(payload: &Value) -> Value {
        let action = payload.get("action").and_then(Value::as_object);
        let action_type = action
            .and_then(|a| {
                let t = a.get("type").and_then(Value::as_str)?;
                if t == "multiSig" {
                    a.get("payload")?
                        .get("action")?
                        .get("type")?
                        .as_str()
                } else {
                    Some(t)
                }
            })
            .unwrap_or("default");

        let inner_action = action.and_then(|a| {
            if a.get("type").and_then(Value::as_str) == Some("multiSig") {
                a.get("payload")?.get("action")
            } else {
                payload.get("action")
            }
        });

        match action_type {
            "order" => {
                let count = inner_action
                    .and_then(|a| a.get("orders"))
                    .and_then(Value::as_array)
                    .map(|a| a.len())
                    .unwrap_or(1);
                let statuses: Vec<Value> = (0..count)
                    .map(|i| json!({ "resting": { "oid": 1000 + i } }))
                    .collect();
                json!({
                    "status": "ok",
                    "response": { "type": "order", "data": { "statuses": statuses } }
                })
            }
            "batchModify" => {
                let count = inner_action
                    .and_then(|a| a.get("modifies"))
                    .and_then(Value::as_array)
                    .map(|a| a.len())
                    .unwrap_or(1);
                let statuses: Vec<Value> = (0..count)
                    .map(|i| json!({ "resting": { "oid": 2000 + i } }))
                    .collect();
                json!({
                    "status": "ok",
                    "response": { "type": "order", "data": { "statuses": statuses } }
                })
            }
            "cancel" | "cancelByCloid" => {
                let count = inner_action
                    .and_then(|a| a.get("cancels"))
                    .and_then(Value::as_array)
                    .map(|a| a.len())
                    .unwrap_or(1);
                let statuses: Vec<Value> = (0..count).map(|_| json!("success")).collect();
                json!({
                    "status": "ok",
                    "response": { "type": "cancel", "data": { "statuses": statuses } }
                })
            }
            "twapOrder" => json!({
                "status": "ok",
                "response": { "type": "twapOrder", "data": { "status": { "running": { "twapId": 42 } } } }
            }),
            "twapCancel" => json!({
                "status": "ok",
                "response": { "type": "twapCancel", "data": { "status": "success" } }
            }),
            "trailingStop" => json!({
                "status": "ok",
                "response": { "type": "trailingStop", "data": { "oid": 999 } }
            }),
            "createSubAccount" => json!({
                "status": "ok",
                "response": { "type": "createSubAccount", "data": ADDR_B }
            }),
            "createVault" => json!({
                "status": "ok",
                "response": { "type": "createVault", "data": ADDR_C }
            }),
            _ => json!({
                "status": "ok",
                "response": { "type": "default" }
            }),
        }
    }
}

#[async_trait]
impl RequestTransport for MockExchangeTransport {
    fn is_testnet(&self) -> bool {
        self.is_testnet
    }

    async fn request(
        &self,
        endpoint: Endpoint,
        payload: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(HyperliquidError::transport("Request aborted"));
        }
        self.calls.lock().push(RecordedCall {
            endpoint,
            payload: payload.clone(),
            raw_json: None,
        });
        if endpoint == Endpoint::Info {
            let kind = payload.get("type").and_then(Value::as_str).unwrap_or("");
            return Ok(match kind {
                "meta" => json!({ "universe": [{ "name": "BTC", "szDecimals": 5 }, { "name": "ETH", "szDecimals": 4 }] }),
                "spotMeta" => json!({ "tokens": [], "universe": [] }),
                "outcomeMeta" => json!({ "outcomes": [], "questions": [] }),
                _ => json!({}),
            });
        }
        if let Some(ref handler) = *self.custom_response.lock() {
            return handler(payload);
        }
        Ok(Self::default_ok_response(payload))
    }

    async fn request_raw_json(
        &self,
        endpoint: Endpoint,
        raw_json: String,
        payload_for_billing: &Value,
        cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(HyperliquidError::transport("Request aborted"));
        }
        self.raw_json_hits.fetch_add(1, Ordering::Relaxed);
        self.calls.lock().push(RecordedCall {
            endpoint,
            payload: payload_for_billing.clone(),
            raw_json: Some(raw_json),
        });
        if let Some(ref handler) = *self.custom_response.lock() {
            return handler(payload_for_billing);
        }
        Ok(Self::default_ok_response(payload_for_billing))
    }
}

fn object_keys(v: &Value) -> Vec<&str> {
    v.as_object()
        .expect("JSON object")
        .keys()
        .map(String::as_str)
        .collect()
}

fn client_with_fake_clock(
    transport: Arc<dyn RequestTransport>,
    wallet: Arc<dyn Wallet>,
    wall_ms: i64,
) -> (ExchangeClient, Arc<FakeRuntime>) {
    let runtime = Arc::new(FakeRuntime::new(wall_ms));
    let nm = Arc::new(NonceManager::with_config(1000, runtime.clone()));
    let cfg = ExchangeConfig::new(transport, ExchangeSigner::Single(wallet))
        .with_runtime(runtime.clone())
        .with_nonce_manager(nm)
        .with_symbol_converter(sample_symbol_converter());
    (ExchangeClient::new(cfg).expect("valid config"), runtime)
}

// ============================================================================
// 1. All 17 EIP-712 User-Signed Specs
// ============================================================================

#[test]
fn all_17_eip712_specs_are_valid_and_ordered() {
    assert_eq!(ALL_USER_SIGNED_SPECS.len(), 17);
    let mut time_specs = Vec::new();
    let mut nonce_specs = Vec::new();
    for spec in ALL_USER_SIGNED_SPECS {
        validate_user_signed_spec(spec).expect("valid user-signed spec");
        assert_eq!(spec.fields[0].name, "hyperliquidChain");
        assert_eq!(spec.fields[0].field_type, "string");
        let nf = nonce_field_name(spec);
        assert_eq!(try_nonce_field_name(spec).unwrap(), nf);
        if nf == "time" {
            time_specs.push(spec.primary_type);
        } else {
            nonce_specs.push(spec.primary_type);
        }
    }
    assert_eq!(
        time_specs,
        vec![
            "HyperliquidTransaction:SpotSend",
            "HyperliquidTransaction:UsdSend",
            "HyperliquidTransaction:Withdraw",
        ]
    );
    assert_eq!(nonce_specs.len(), 14);
}

// ============================================================================
// 2. All 20 User-Signed ExchangeClient Methods + Special Rules + Multi-Sig
// ============================================================================

#[tokio::test]
async fn all_20_user_signed_methods_wire_format_and_guards() {
    let transport = MockExchangeTransport::new(true);
    let wallet = unique_wallet(101);
    let wall_ms = 1_750_000_000_000i64;
    let (client, _rt) = client_with_fake_clock(transport.clone(), wallet, wall_ms);

    // 1. approveAgent (named)
    client
        .approve_agent(ApproveAgentParams {
            agent_address: ADDR_A.to_owned(),
            agent_name: Some("mybot".to_owned()),
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(
        object_keys(&p["action"]),
        vec![
            "type",
            "signatureChainId",
            "hyperliquidChain",
            "agentAddress",
            "agentName",
            "nonce"
        ]
    );
    assert_eq!(p["action"]["type"], "approveAgent");
    assert_eq!(p["action"]["hyperliquidChain"], "Testnet");
    assert_eq!(p["action"]["agentAddress"], ADDR_A_LOWER);
    assert_eq!(p["action"]["agentName"], "mybot");
    assert_eq!(p["action"]["nonce"], p["nonce"]);

    // 1b. approveAgent (unnamed -> omits agentName on wire!)
    client
        .approve_agent(ApproveAgentParams {
            agent_address: ADDR_A.to_owned(),
            agent_name: None,
        })
        .await
        .unwrap();
    let p_unnamed = transport.last_payload();
    assert_eq!(
        object_keys(&p_unnamed["action"]),
        vec![
            "type",
            "signatureChainId",
            "hyperliquidChain",
            "agentAddress",
            "nonce"
        ]
    );
    assert!(p_unnamed["action"].get("agentName").is_none());

    // 1c. approveAgent valid_until > 180d rejected EVEN WITH skip_validation: true!
    let too_far = (wall_ms + MAX_AGENT_EXPIRATION_MS + 1) as u64;
    let err = client
        .approve_agent_with_options(
            ApproveAgentParams {
                agent_address: ADDR_A.to_owned(),
                agent_name: Some(format!("bot valid_until {too_far}")),
            },
            ExchangeRequestOptions::default().with_skip_validation(true),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("180 days"));

    // 1d. approveAgent base name > 16 chars rejected, but 16 chars + valid_until accepted
    let ok_until = (wall_ms + 86_400_000) as u64;
    client
        .approve_agent(ApproveAgentParams {
            agent_address: ADDR_A.to_owned(),
            agent_name: Some(format!("1234567890123456 valid_until {ok_until}")),
        })
        .await
        .unwrap();
    assert!(client
        .approve_agent(ApproveAgentParams {
            agent_address: ADDR_A.to_owned(),
            agent_name: Some("12345678901234567".to_owned()),
        })
        .await
        .is_err());

    // 2. approveBuilderFee
    client
        .approve_builder_fee(ApproveBuilderFeeParams {
            max_fee_rate: "0.01%".to_owned(),
            builder: ADDR_A.to_owned(),
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(
        object_keys(&p["action"]),
        vec![
            "type",
            "signatureChainId",
            "hyperliquidChain",
            "maxFeeRate",
            "builder",
            "nonce"
        ]
    );
    assert_eq!(p["action"]["builder"], ADDR_A_LOWER);

    // 3 & 4. cDeposit + stakingDeposit alias
    client.c_deposit(CDepositParams { wei: 100 }).await.unwrap();
    assert_eq!(transport.last_payload()["action"]["type"], "cDeposit");
    client
        .staking_deposit(StakingDepositParams { wei: 200 })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["type"], "cDeposit");
    assert_eq!(transport.last_payload()["action"]["wei"], 200);

    // 5. convertToMultiSigUser (sorts & lowercases authorizedUsers, stringifies compact JSON)
    client
        .convert_to_multi_sig_user(ConvertToMultiSigUserParams {
            signers: MultiSigSignersInput::Signers(MultiSigSignersConfig {
                authorized_users: vec![ADDR_A.to_owned(), ADDR_B.to_owned()],
                threshold: 2,
            }),
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"]["type"], "convertToMultiSigUser");
    assert_eq!(
        p["action"]["signers"],
        format!("{{\"authorizedUsers\":[\"{ADDR_B}\",\"{ADDR_A_LOWER}\"],\"threshold\":2}}")
    );
    // Null variant -> "null"
    client
        .convert_to_multi_sig_user(ConvertToMultiSigUserParams {
            signers: MultiSigSignersInput::Null,
        })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["signers"], "null");

    // 6 & 7. cWithdraw + stakingWithdraw alias
    client
        .c_withdraw(CWithdrawParams { wei: 50 })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["type"], "cWithdraw");
    client
        .staking_withdraw(StakingWithdrawParams { wei: 75 })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["type"], "cWithdraw");

    // 8. linkStakingUser
    client
        .link_staking_user(LinkStakingUserParams {
            user: ADDR_A.to_owned(),
            is_finalize: true,
        })
        .await
        .unwrap();
    assert_eq!(
        object_keys(&transport.last_payload()["action"]),
        vec![
            "type",
            "signatureChainId",
            "hyperliquidChain",
            "user",
            "isFinalize",
            "nonce"
        ]
    );

    // 9. sendAsset
    client
        .send_asset(SendAssetParams {
            destination: ADDR_A.to_owned(),
            source_dex: "".to_owned(),
            destination_dex: "spot".to_owned(),
            token: "USDC:0x123".to_owned(),
            amount: "010.500".to_owned(),
            from_sub_account: None,
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"]["amount"], "10.5");
    assert_eq!(p["action"]["fromSubAccount"], "");
    assert_eq!(
        object_keys(&p["action"]),
        vec![
            "type",
            "signatureChainId",
            "hyperliquidChain",
            "destination",
            "sourceDex",
            "destinationDex",
            "token",
            "amount",
            "fromSubAccount",
            "nonce"
        ]
    );

    // 10. sendToEvmWithData
    client
        .send_to_evm_with_data(SendToEvmWithDataParams {
            token: "USDC".to_owned(),
            amount: "1.50".to_owned(),
            source_dex: "".to_owned(),
            destination_recipient: ADDR_B.to_owned(),
            address_encoding: AddressEncoding::Hex,
            destination_chain_id: 999,
            gas_limit: 21_000,
            data: "0xdeadbeef".to_owned(),
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(
        object_keys(&p["action"]),
        vec![
            "type",
            "signatureChainId",
            "hyperliquidChain",
            "token",
            "amount",
            "sourceDex",
            "destinationRecipient",
            "addressEncoding",
            "destinationChainId",
            "gasLimit",
            "data",
            "nonce"
        ]
    );

    // 11. spotSend (uses `time`!)
    client
        .spot_send(SpotSendParams {
            destination: ADDR_A.to_owned(),
            token: "HYPE:0x1".to_owned(),
            amount: "5.00".to_owned(),
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(
        object_keys(&p["action"]),
        vec![
            "type",
            "signatureChainId",
            "hyperliquidChain",
            "destination",
            "token",
            "amount",
            "time"
        ]
    );
    assert_eq!(p["action"]["time"], p["nonce"]);

    // 12. stakingLinkDisableTradingUser
    client
        .staking_link_disable_trading_user(StakingLinkDisableTradingUserParams {
            trading_user: ADDR_A.to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["type"],
        "stakingLinkDisableTradingUser"
    );

    // 13. tokenDelegate
    client
        .token_delegate(TokenDelegateParams {
            validator: ADDR_A.to_owned(),
            wei: 500,
            is_undelegate: false,
        })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["type"], "tokenDelegate");

    // 14. usdClassTransfer (plain decimal AND subaccount string)
    client
        .usd_class_transfer(UsdClassTransferParams {
            amount: "25.00".to_owned(),
            to_perp: true,
        })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["amount"], "25");
    client
        .usd_class_transfer(UsdClassTransferParams {
            amount: format!("10.5 subaccount:{ADDR_B}"),
            to_perp: false,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["amount"],
        format!("10.5 subaccount:{ADDR_B}")
    );

    // 15. usdSend (uses `time`!)
    client
        .usd_send(UsdSendParams {
            destination: ADDR_B.to_owned(),
            amount: "100".to_owned(),
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"]["type"], "usdSend");
    assert_eq!(p["action"]["time"], p["nonce"]);

    // 16. userDexAbstraction
    client
        .user_dex_abstraction(UserDexAbstractionParams {
            user: ADDR_A.to_owned(),
            enabled: true,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["type"],
        "userDexAbstraction"
    );

    // 17. userPortfolioMargin
    client
        .user_portfolio_margin(UserPortfolioMarginParams {
            user: ADDR_A.to_owned(),
            enabled: true,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["type"],
        "userPortfolioMargin"
    );

    // 18. userSetAbstraction (single-wallet sends verbose string)
    client
        .user_set_abstraction(UserSetAbstractionParams {
            user: ADDR_A.to_owned(),
            abstraction: UserAbstraction::Disabled,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["abstraction"],
        "disabled"
    );

    // 19 & 20. withdraw3 + withdraw alias (uses `time`!)
    client
        .withdraw3(Withdraw3Params {
            destination: ADDR_A.to_owned(),
            amount: "12.340".to_owned(),
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"]["type"], "withdraw3");
    assert_eq!(p["action"]["amount"], "12.34");
    assert_eq!(p["action"]["time"], p["nonce"]);

    client
        .withdraw(WithdrawParams {
            destination: ADDR_B.to_owned(),
            amount: "5".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["type"], "withdraw3");

    // User-signed rejects explicit vault_address / expires_after
    assert!(client
        .usd_send_with_options(
            UsdSendParams {
                destination: ADDR_B.to_owned(),
                amount: "1".to_owned(),
            },
            ExchangeRequestOptions::default().with_vault_address(ADDR_B),
        )
        .await
        .is_err());
}

#[tokio::test]
async fn multi_sig_user_signed_and_l1_special_transforms() {
    let transport = MockExchangeTransport::new(false);
    let w1: Arc<dyn Wallet> = Arc::new(PrivateKeyWallet::from_hex(TEST_KEY_1).unwrap());
    let w2: Arc<dyn Wallet> = Arc::new(PrivateKeyWallet::from_hex(TEST_KEY_2).unwrap());
    let rt = Arc::new(FakeRuntime::new(1_750_000_000_000));
    let nm = Arc::new(NonceManager::with_config(1000, rt.clone()));

    let signer = ExchangeSigner::multi_sig(vec![w1.clone(), w2.clone()], ADDR_A).unwrap();
    let client = ExchangeClient::new(
        ExchangeConfig::new(transport.clone(), signer)
            .with_runtime(rt.clone())
            .with_nonce_manager(nm),
    )
    .unwrap();

    // Multi-sig userSetAbstraction: "disabled" -> "i", "unifiedAccount" -> "u", "portfolioMargin" -> "p"
    for (mode, expected_code) in [
        (UserAbstraction::Disabled, "i"),
        (UserAbstraction::UnifiedAccount, "u"),
        (UserAbstraction::PortfolioMargin, "p"),
        (UserAbstraction::DexAbstraction, "dexAbstraction"),
    ] {
        client
            .user_set_abstraction(UserSetAbstractionParams {
                user: ADDR_B.to_owned(),
                abstraction: mode,
            })
            .await
            .unwrap();
        let p = transport.last_payload();
        assert_eq!(p["action"]["type"], "multiSig");
        assert_eq!(p["action"]["payload"]["multiSigUser"], ADDR_A_LOWER);
        assert_eq!(p["action"]["payload"]["outerSigner"], w1.address());
        assert_eq!(p["action"]["signatures"].as_array().unwrap().len(), 2);
        assert_eq!(
            p["action"]["payload"]["action"]["abstraction"],
            expected_code
        );
    }

    // Multi-sig unnamed approveAgent omits agentName from payload.action
    client
        .approve_agent(ApproveAgentParams {
            agent_address: ADDR_B.to_owned(),
            agent_name: None,
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"]["type"], "multiSig");
    assert!(p["action"]["payload"]["action"].get("agentName").is_none());

    // Multi-sig L1 order
    client
        .order(OrderRequestParams {
            orders: vec![sample_order_params(0)],
            grouping: Some(OrderGrouping::Na),
            builder: None,
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"]["type"], "multiSig");
    assert_eq!(p["action"]["payload"]["action"]["type"], "order");
    assert_eq!(p["action"]["signatures"].as_array().unwrap().len(), 2);

    // Multi-sig validation rejects empty signers
    assert!(ExchangeSigner::multi_sig(vec![], ADDR_A).is_err());
}

// ============================================================================
// 3. All 47 L1-Signed ExchangeClient Methods + Guards + Coin Resolution
// ============================================================================

#[tokio::test]
async fn all_47_l1_methods_wire_format_and_coin_resolution() {
    let transport = MockExchangeTransport::new(false);
    let wallet = unique_wallet(202);
    let wall_ms = 1_750_000_000_000i64;
    let (client, _rt) = client_with_fake_clock(transport.clone(), wallet, wall_ms);

    // 1. activateOutcomeDeployer
    client
        .activate_outcome_deployer(ActivateOutcomeDeployerAction::Activate {
            venue_name: "abc".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "activateOutcomeDeployer", "activate": { "venueName": "abc" } })
    );
    client
        .activate_outcome_deployer(ActivateOutcomeDeployerAction::Deactivate)
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "activateOutcomeDeployer", "deactivate": null })
    );

    // 2. agentEnableDexAbstraction
    client.agent_enable_dex_abstraction().await.unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "agentEnableDexAbstraction" })
    );

    // 3. agentSendAsset (injects allocated nonce into action.nonce!)
    client
        .agent_send_asset(AgentSendAssetParams {
            destination: ADDR_A.to_owned(),
            source_dex: "".to_owned(),
            destination_dex: "spot".to_owned(),
            token: "USDC:0x1".to_owned(),
            amount: "10.0".to_owned(),
            from_sub_account: None,
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"]["type"], "agentSendAsset");
    assert_eq!(p["action"]["nonce"], p["nonce"]);
    assert!(p["nonce"].as_u64().unwrap() >= wall_ms as u64);

    // 4. agentSetAbstraction
    client
        .agent_set_abstraction(AgentSetAbstractionParams {
            abstraction: AgentAbstraction::U,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "agentSetAbstraction", "abstraction": "u" })
    );

    // 5. authorizeAqav2Role
    client
        .authorize_aqav2_role(AuthorizeAqav2RoleParams {
            token: 1,
            role: Aqav2Role::Technical,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "authorizeAqav2Role", "token": 1, "role": "technical" })
    );

    // 6. batchModify [coin]
    client
        .batch_modify(BatchModifyParams {
            modifies: vec![ModifyItem {
                oid: OidOrCloid::Cloid(CLOID_UPPER.to_owned()),
                order: OrderParams {
                    coin: Some("ETH".to_owned()),
                    ..sample_order_params(999)
                },
            }],
            a: Some(true),
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"]["type"], "batchModify");
    assert_eq!(p["action"]["modifies"][0]["oid"], CLOID_LOWER);
    assert_eq!(p["action"]["modifies"][0]["order"]["a"], 1); // ETH -> 1
    assert_eq!(p["action"]["a"], true);

    // 7. borrowLend
    client
        .borrow_lend(BorrowLendParams {
            operation: BorrowLendOperation::Supply,
            token: 0,
            amount: None,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "borrowLend", "operation": "supply", "token": 0, "amount": null })
    );

    // 8. cancel [coin]
    client
        .cancel(CancelParams {
            cancels: vec![CancelItem {
                a: 99,
                coin: Some("HYPE/USDC".to_owned()),
                o: 12345,
            }],
            f: Some(true),
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"]["cancels"][0]["a"], 10107); // HYPE/USDC -> 10107
    assert_eq!(p["action"]["f"], true);

    // 9. cancelByCloid [coin]
    client
        .cancel_by_cloid(CancelByCloidParams {
            cancels: vec![CancelByCloidItem {
                asset: 99,
                coin: Some("test:ABC".to_owned()),
                cloid: CLOID_UPPER.to_owned(),
            }],
            f: None,
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"]["cancels"][0]["asset"], 110000);
    assert_eq!(p["action"]["cancels"][0]["cloid"], CLOID_LOWER);

    // 10. cDeposit2
    client.c_deposit2(CDeposit2Params { wei: 1 }).await.unwrap();
    assert_eq!(transport.last_payload()["action"]["type"], "cDeposit2");

    // 11. claimRewards
    client.claim_rewards().await.unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "claimRewards" })
    );

    // 12. createSubAccount
    let sub = client
        .create_sub_account(CreateSubAccountParams {
            name: "alpha".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(sub.response.data, ADDR_B);

    // 13. createVault (injects allocated nonce into action.nonce!)
    let vault = client
        .create_vault(CreateVaultParams {
            name: "My Vault".to_owned(),
            description: "A test trading vault description".to_owned(),
            initial_usd: MIN_CREATE_VAULT_INITIAL_USD,
        })
        .await
        .unwrap();
    assert_eq!(vault.response.data, ADDR_C);
    let p = transport.last_payload();
    assert_eq!(p["action"]["type"], "createVault");
    assert_eq!(p["action"]["nonce"], p["nonce"]);
    assert_eq!(
        object_keys(&p["action"]),
        vec!["type", "name", "description", "initialUsd", "nonce"]
    );

    // 14 & 15. cSignerAction & validatorSignerAction alias ("type": "CSignerAction")
    client
        .c_signer_action(CSignerAction::JailSelf)
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "CSignerAction", "jailSelf": null })
    );
    client
        .validator_signer_action(ValidatorSignerAction::UnjailSelf)
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "CSignerAction", "unjailSelf": null })
    );

    // 16 & 17. cValidatorAction & validatorAction alias ("type": "CValidatorAction")
    client
        .c_validator_action(CValidatorAction::Unregister)
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "CValidatorAction", "unregister": null })
    );
    client
        .validator_action(ValidatorAction::ChangeProfile(ChangeValidatorProfile {
            node_ip: Some(ValidatorNodeIp {
                ip: "127.0.0.1".to_owned(),
            }),
            name: Some("val".to_owned()),
            description: None,
            unjailed: true,
            disable_delegations: None,
            commission_bps: Some(100),
            signer: Some(ADDR_A.to_owned()),
        }))
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"]["type"], "CValidatorAction");
    assert_eq!(p["action"]["changeProfile"]["signer"], ADDR_A_LOWER);
    assert_eq!(p["action"]["changeProfile"]["node_ip"]["Ip"], "127.0.0.1");

    // 18. evmUserModify
    client
        .evm_user_modify(EvmUserModifyParams {
            using_big_blocks: true,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "evmUserModify", "usingBigBlocks": true })
    );

    // 19. finalizeEvmContract
    client
        .finalize_evm_contract(FinalizeEvmContractParams {
            token: 5,
            input: FinalizeEvmContractInput::Create { nonce: 7 },
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "finalizeEvmContract", "token": 5, "input": { "create": { "nonce": 7 } } })
    );
    client
        .finalize_evm_contract(FinalizeEvmContractParams {
            token: 5,
            input: FinalizeEvmContractInput::FirstStorageSlot,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["input"],
        "firstStorageSlot"
    );

    // 20. gossipPriorityBid
    client
        .gossip_priority_bid(GossipPriorityBidParams {
            slot_id: 2,
            ip: "1.2.3.4".to_owned(),
            max_gas: 50_000,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["type"],
        "gossipPriorityBid"
    );

    // 21. hip3LiquidatorTransfer
    client
        .hip3_liquidator_transfer(Hip3LiquidatorTransferParams {
            dex: "xyz".to_owned(),
            ntl: 10_000,
            is_deposit: true,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["type"],
        "hip3LiquidatorTransfer"
    );

    // 22. modify [coin]
    client
        .modify(ModifyParams {
            oid: OidOrCloid::Oid(555),
            order: OrderParams {
                coin: Some("BTC".to_owned()),
                ..sample_order_params(99)
            },
            a: None,
        })
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"]["type"], "modify");
    assert_eq!(p["action"]["order"]["a"], 0); // BTC -> 0

    // 23. noop (explicit nonce!)
    let explicit_nonce = (wall_ms + 12345) as u64;
    client.noop(NoopParams { nonce: explicit_nonce }).await.unwrap();
    let p = transport.last_payload();
    assert_eq!(p["action"], json!({ "type": "noop" }));
    assert_eq!(p["nonce"], explicit_nonce);

    // 24. order [coin] + exact OrderWire key order + vaultAddress + expiresAfter
    let exp = (wall_ms + 60_000) as u64;
    client
        .order_with_options(
            OrderRequestParams {
                orders: vec![OrderParams {
                    coin: Some("BTC".to_owned()),
                    ..sample_order_params(99)
                }],
                grouping: Some(OrderGrouping::Priority { p: 500 }),
                builder: Some(BuilderFee {
                    b: ADDR_A.to_owned(),
                    f: 10,
                    s: Some(vec![SubBuilder {
                        b: ADDR_B.to_owned(),
                        s: 50_000,
                    }]),
                }),
            },
            ExchangeRequestOptions::default()
                .with_vault_address(ADDR_A)
                .with_expires_after(exp),
        )
        .await
        .unwrap();
    let p = transport.last_payload();
    assert_eq!(
        object_keys(&p),
        vec!["action", "signature", "nonce", "vaultAddress", "expiresAfter"]
    );
    assert_eq!(p["vaultAddress"], ADDR_A_LOWER);
    assert_eq!(p["expiresAfter"], exp);
    assert_eq!(
        object_keys(&p["action"]),
        vec!["type", "orders", "grouping", "builder"]
    );
    assert_eq!(
        object_keys(&p["action"]["orders"][0]),
        vec!["a", "b", "p", "s", "r", "t", "c"]
    );
    assert_eq!(p["action"]["orders"][0]["a"], 0);
    assert_eq!(p["action"]["orders"][0]["p"], "30000");
    assert_eq!(p["action"]["orders"][0]["s"], "0.1");
    assert_eq!(p["action"]["orders"][0]["c"], CLOID_LOWER);
    assert_eq!(p["action"]["grouping"], json!({ "p": 500 }));

    // 25. outcomeDeploy
    client
        .outcome_deploy(OutcomeDeployParams {
            venue: "poly".to_owned(),
            operation: OutcomeDeployOperation::RegisterStandaloneOutcomeFromTemplate(
                OutcomeTemplateWithFeeScale {
                    id: "tmpl1".to_owned(),
                    keyword_to_value: vec![("k".to_owned(), "v".to_owned())],
                    deployer_fee_scale: "1.50".to_owned(),
                },
            ),
        })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["type"], "outcomeDeploy");

    // 26. perpDeploy
    client
        .perp_deploy(PerpDeployAction::DisableDex("xyz".to_owned()))
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "perpDeploy", "disableDex": "xyz" })
    );
    // setFeeTrialsDisabled
    client
        .perp_deploy(PerpDeployAction::SetFeeTrialsDisabled {
            dex: "xyz".to_owned(),
            disabled: true,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "perpDeploy", "setFeeTrialsDisabled": { "dex": "xyz", "disabled": true } })
    );
    // setFundingPremiumFormulas
    client
        .perp_deploy(PerpDeployAction::SetFundingPremiumFormulas(vec![
            ("xyz:A".to_owned(), PerpFundingPremiumFormula::S),
            ("xyz:B".to_owned(), PerpFundingPremiumFormula::M),
        ]))
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({
            "type": "perpDeploy",
            "setFundingPremiumFormulas": [["xyz:A", "s"], ["xyz:B", "m"]]
        })
    );
    // setExternalPerpPxBounds (decimal + null, rejects negative)
    client
        .perp_deploy(PerpDeployAction::SetExternalPerpPxBounds(vec![
            ("xyz:A".to_owned(), Some("0.050".to_owned())),
            ("xyz:B".to_owned(), None),
        ]))
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({
            "type": "perpDeploy",
            "setExternalPerpPxBounds": [["xyz:A", "0.05"], ["xyz:B", null]]
        })
    );
    assert!(client
        .perp_deploy(PerpDeployAction::SetExternalPerpPxBounds(vec![(
            "xyz:A".to_owned(),
            Some("-0.05".to_owned()),
        )]))
        .await
        .is_err());
    // registerAsset2 & registerAsset with starSchema (object, null, omitted)
    let schema_with_star = PerpDeploySchema {
        full_name: "Test".to_owned(),
        collateral_token: 0,
        oracle_updater: None,
        is_star: None,
        star_schema: Some(Some(Hip3StarSchemaInput {
            block_portfolio_margin: true,
        })),
    };
    let schema_roundtrip: PerpDeploySchema =
        serde_json::from_value(serde_json::to_value(&schema_with_star).unwrap()).unwrap();
    assert_eq!(schema_roundtrip, schema_with_star);
    let schema_null_star = PerpDeploySchema {
        full_name: "Test".to_owned(),
        collateral_token: 0,
        oracle_updater: None,
        is_star: None,
        star_schema: Some(None),
    };
    let schema_null_roundtrip: PerpDeploySchema =
        serde_json::from_value(serde_json::to_value(&schema_null_star).unwrap()).unwrap();
    assert_eq!(schema_null_roundtrip, schema_null_star);
    let schema_omitted_star: PerpDeploySchema = serde_json::from_value(json!({
        "fullName": "Test",
        "collateralToken": 0,
        "oracleUpdater": null
    }))
    .unwrap();
    assert_eq!(schema_omitted_star.star_schema, None);

    client
        .perp_deploy(PerpDeployAction::RegisterAsset2 {
            max_gas: None,
            asset_request: PerpRegisterAsset2Request {
                coin: "test:BTC".to_owned(),
                sz_decimals: 3,
                oracle_px: "100".to_owned(),
                margin_table_id: 1,
                margin_mode: PerpMarginMode::Normal,
            },
            dex: "test".to_owned(),
            schema: Some(schema_with_star),
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["registerAsset2"]["schema"]["starSchema"],
        json!({ "blockPortfolioMargin": true })
    );
    client
        .perp_deploy(PerpDeployAction::RegisterAsset {
            max_gas: None,
            asset_request: PerpRegisterAssetRequest {
                coin: "test:BTC".to_owned(),
                sz_decimals: 3,
                oracle_px: "100".to_owned(),
                margin_table_id: 1,
                only_isolated: false,
            },
            dex: "test".to_owned(),
            schema: Some(schema_null_star),
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["registerAsset"]["schema"]["starSchema"],
        json!(null)
    );
    // Star operation blockPortfolioMargin
    client
        .perp_deploy(PerpDeployAction::Star {
            dex: "xyz".to_owned(),
            operation: PerpDeployStarOperation::BlockPortfolioMargin(true),
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({
            "type": "perpDeploy",
            "star": { "dex": "xyz", "operation": { "blockPortfolioMargin": true } }
        })
    );
    // SetSubDeployers hip3Star: blockPortfolioMargin
    client
        .perp_deploy(PerpDeployAction::SetSubDeployers {
            dex: "xyz".to_owned(),
            sub_deployers: vec![PerpSubDeployer {
                variant: PerpSubDeployerVariant::Hip3Star(
                    Hip3StarSubDeployerVariant::BlockPortfolioMargin,
                ),
                user: ADDR_B.to_owned(),
                allowed: true,
            }],
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["setSubDeployers"]["subDeployers"][0]["variant"],
        json!({ "hip3Star": "blockPortfolioMargin" })
    );
    // Star proxy order rejects non-reduce-only orders
    assert!(client
        .perp_deploy(PerpDeployAction::Star {
            dex: "xyz".to_owned(),
            operation: PerpDeployStarOperation::Proxy {
                user: ADDR_B.to_owned(),
                operation: StarProxyOperation::Order(OrderRequestParams {
                    orders: vec![sample_order_params(0)], // r: false
                    grouping: None,
                    builder: None,
                }),
            },
        })
        .await
        .is_err());

    // 27. registerReferrer
    client
        .register_referrer(RegisterReferrerParams {
            code: "BLOX".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["type"],
        "registerReferrer"
    );

    // 28. reserveRequestWeight
    client
        .reserve_request_weight(ReserveRequestWeightParams {
            weight: 100,
            destination: Some(ADDR_A.to_owned()),
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["destination"],
        ADDR_A_LOWER
    );

    // 29. scheduleCancel (+5s guard even under skip_validation!)
    assert!(client
        .schedule_cancel_with_options(
            ScheduleCancelParams {
                time: Some((wall_ms + 4_999) as u64),
            },
            ExchangeRequestOptions::default().with_skip_validation(true),
        )
        .await
        .is_err());
    client
        .schedule_cancel(ScheduleCancelParams {
            time: Some((wall_ms + 5_000) as u64),
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "scheduleCancel", "time": (wall_ms + 5_000) as u64 })
    );
    client
        .schedule_cancel(ScheduleCancelParams { time: None })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "scheduleCancel" })
    );

    // 30. setDisplayName
    client
        .set_display_name(SetDisplayNameParams {
            display_name: "trader".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["type"], "setDisplayName");

    // 31. setReferrer
    client
        .set_referrer(SetReferrerParams {
            code: "BLOX".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["type"], "setReferrer");

    // 32. spotDeploy
    client
        .spot_deploy(SpotDeployAction::EnableQuoteToken { token: 0 })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "spotDeploy", "enableQuoteToken": { "token": 0 } })
    );

    // 33. spotUser
    client
        .spot_user(SpotUserParams {
            toggle_spot_dusting: ToggleSpotDusting { opt_out: true },
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "spotUser", "toggleSpotDusting": { "optOut": true } })
    );

    // 34. subAccountModify
    client
        .sub_account_modify(SubAccountModifyParams {
            sub_account_user: ADDR_A.to_owned(),
            name: "renamed".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["subAccountUser"],
        ADDR_A_LOWER
    );

    // 35. subAccountSpotTransfer
    client
        .sub_account_spot_transfer(SubAccountSpotTransferParams {
            sub_account_user: ADDR_A.to_owned(),
            is_deposit: true,
            token: "USDC:0x1".to_owned(),
            amount: "100.00".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["amount"], "100");

    // 36. subAccountTransfer
    client
        .sub_account_transfer(SubAccountTransferParams {
            sub_account_user: ADDR_A.to_owned(),
            is_deposit: false,
            usd: 1_000_000,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["type"],
        "subAccountTransfer"
    );

    // 37. topUpIsolatedOnlyMargin [coin]
    client
        .top_up_isolated_only_margin(TopUpIsolatedOnlyMarginParams {
            asset: 99,
            coin: Some("ETH".to_owned()),
            leverage: "3.50".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["asset"], 1);
    assert_eq!(transport.last_payload()["action"]["leverage"], "3.5");

    // 38. trailingStop [coin]
    let ts_resp = client
        .trailing_stop(TrailingStopParams {
            asset: 99,
            coin: Some("BTC".to_owned()),
            is_buy: false,
            sz: "0.50".to_owned(),
            reduce_only: true,
            retracement: TrailingStopRetracement::Pct {
                pct: "1.5%".to_owned(),
            },
            activation_px: None,
        })
        .await
        .unwrap();
    assert_eq!(ts_resp.response.data, TrailingStopData::Placed { oid: 999 });
    assert_eq!(transport.last_payload()["action"]["asset"], 0);
    assert_eq!(transport.last_payload()["action"]["activationPx"], Value::Null);

    // 39. twapCancel [coin]
    let tc_resp = client
        .twap_cancel(TwapCancelParams {
            a: 99,
            coin: Some("ETH".to_owned()),
            t: 42,
        })
        .await
        .unwrap();
    assert_eq!(tc_resp.response.data.status, CancelStatus::Success);
    assert_eq!(transport.last_payload()["action"]["a"], 1);

    // 40. twapOrder [coin]
    let to_resp = client
        .twap_order(TwapOrderParams {
            twap: TwapParams {
                a: 99,
                coin: Some("BTC".to_owned()),
                b: true,
                s: "1.00".to_owned(),
                r: false,
                m: 30,
                t: false,
            },
            details: Some(TwapDetails {
                t: Some(TwapTargetPrice {
                    p: "50000.0".to_owned(),
                    a: true,
                }),
                s: None,
            }),
        })
        .await
        .unwrap();
    assert_eq!(
        to_resp.response.data.status,
        TwapOrderStatus::Running { twap_id: 42 }
    );
    assert_eq!(transport.last_payload()["action"]["twap"]["a"], 0);
    assert_eq!(transport.last_payload()["action"]["details"]["s"], Value::Null);

    // 41. updateIsolatedMargin [coin]
    client
        .update_isolated_margin(UpdateIsolatedMarginParams {
            asset: 99,
            coin: Some("ETH".to_owned()),
            is_buy: true,
            ntli: -500_000,
        })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["asset"], 1);
    assert_eq!(transport.last_payload()["action"]["ntli"], -500_000);

    // 42. updateLeverage [coin]
    client
        .update_leverage(UpdateLeverageParams {
            asset: 99,
            coin: Some("BTC".to_owned()),
            is_cross: true,
            leverage: 10,
        })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["asset"], 0);

    // 43. userOutcome
    client
        .user_outcome(UserOutcomeAction::MergeOutcome {
            outcome: 7,
            amount: None,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({ "type": "userOutcome", "mergeOutcome": { "outcome": 7, "amount": null } })
    );

    // 44. validatorL1Stream
    client
        .validator_l1_stream(ValidatorL1StreamParams {
            risk_free_rate: "0.050".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(transport.last_payload()["action"]["riskFreeRate"], "0.05");

    // 45. vaultDistribute
    client
        .vault_distribute(VaultDistributeParams {
            vault_address: ADDR_A.to_owned(),
            usd: 0,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["vaultAddress"],
        ADDR_A_LOWER
    );

    // 46. vaultModify
    client
        .vault_modify(VaultModifyParams {
            vault_address: ADDR_A.to_owned(),
            allow_deposits: Some(true),
            always_close_on_withdraw: None,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"],
        json!({
            "type": "vaultModify",
            "vaultAddress": ADDR_A_LOWER,
            "allowDeposits": true,
            "alwaysCloseOnWithdraw": null
        })
    );

    // 47. vaultTransfer
    client
        .vault_transfer(VaultTransferParams {
            vault_address: ADDR_A.to_owned(),
            is_deposit: true,
            usd: 100,
        })
        .await
        .unwrap();
    assert_eq!(
        transport.last_payload()["action"]["type"],
        "vaultTransfer"
    );

    // Unknown coin produces clear error
    let err = client
        .update_leverage(UpdateLeverageParams {
            asset: 0,
            coin: Some("DOES_NOT_EXIST".to_owned()),
            is_cross: true,
            leverage: 5,
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Unknown coin"));

    // Lazy SymbolConverter creation when not pre-injected
    let lazy_transport = MockExchangeTransport::new(false);
    let lazy_rt = Arc::new(FakeRuntime::new(wall_ms));
    let lazy_nm = Arc::new(NonceManager::with_config(1000, lazy_rt.clone()));
    let lazy_client = ExchangeClient::new(
        ExchangeConfig::new(lazy_transport.clone(), ExchangeSigner::Single(unique_wallet(203)))
            .with_runtime(lazy_rt)
            .with_nonce_manager(lazy_nm),
    )
    .unwrap();
    lazy_client
        .update_leverage(UpdateLeverageParams {
            asset: 99,
            coin: Some("ETH".to_owned()),
            is_cross: true,
            leverage: 3,
        })
        .await
        .unwrap();
    assert_eq!(lazy_transport.last_payload()["action"]["asset"], 1);
}

// ============================================================================
// 4. All 67 Action Builders + 3-Stage Sign/Submit/Execute + Lifecycle Methods
// ============================================================================

#[tokio::test]
async fn all_67_builders_and_3_stage_pipeline() {
    let wall_ms = 1_750_000_000_000i64;
    let builders: Vec<CanonicalAction> = vec![
        build_activate_outcome_deployer(ActivateOutcomeDeployerAction::Deactivate).unwrap(),
        build_agent_enable_dex_abstraction().unwrap(),
        build_agent_send_asset(AgentSendAssetParams {
            destination: ADDR_B.to_owned(),
            source_dex: "".to_owned(),
            destination_dex: "spot".to_owned(),
            token: "USDC".to_owned(),
            amount: "1".to_owned(),
            from_sub_account: None,
        })
        .unwrap(),
        build_agent_set_abstraction(AgentSetAbstractionParams {
            abstraction: AgentAbstraction::I,
        })
        .unwrap(),
        build_approve_agent_at(
            ApproveAgentParams {
                agent_address: ADDR_B.to_owned(),
                agent_name: None,
            },
            wall_ms,
        )
        .unwrap(),
        build_approve_builder_fee(ApproveBuilderFeeParams {
            max_fee_rate: "0.1%".to_owned(),
            builder: ADDR_B.to_owned(),
        })
        .unwrap(),
        build_authorize_aqav2_role(AuthorizeAqav2RoleParams {
            token: 1,
            role: Aqav2Role::Treasury,
        })
        .unwrap(),
        build_batch_modify(BatchModifyParams {
            modifies: vec![ModifyItem {
                oid: OidOrCloid::Oid(1),
                order: sample_order_params(0),
            }],
            a: None,
        })
        .unwrap(),
        build_borrow_lend(BorrowLendParams {
            operation: BorrowLendOperation::Borrow,
            token: 0,
            amount: Some("10".to_owned()),
        })
        .unwrap(),
        build_c_deposit(CDepositParams { wei: 1 }).unwrap(),
        build_c_deposit2(CDeposit2Params { wei: 1 }).unwrap(),
        build_c_signer_action(CSignerAction::JailSelf).unwrap(),
        build_c_validator_action(CValidatorAction::Unregister).unwrap(),
        build_c_withdraw(CWithdrawParams { wei: 1 }).unwrap(),
        build_cancel(CancelParams {
            cancels: vec![CancelItem {
                a: 0,
                coin: None,
                o: 1,
            }],
            f: None,
        })
        .unwrap(),
        build_cancel_by_cloid(CancelByCloidParams {
            cancels: vec![CancelByCloidItem {
                asset: 0,
                coin: None,
                cloid: CLOID_LOWER.to_owned(),
            }],
            f: None,
        })
        .unwrap(),
        build_claim_rewards().unwrap(),
        build_convert_to_multi_sig_user(ConvertToMultiSigUserParams {
            signers: MultiSigSignersInput::Null,
        })
        .unwrap(),
        build_create_sub_account(CreateSubAccountParams {
            name: "s1".to_owned(),
        })
        .unwrap(),
        build_create_vault(CreateVaultParams {
            name: "VaultOne".to_owned(),
            description: "Long enough vault description".to_owned(),
            initial_usd: MIN_CREATE_VAULT_INITIAL_USD,
        })
        .unwrap(),
        build_evm_user_modify(EvmUserModifyParams {
            using_big_blocks: false,
        })
        .unwrap(),
        build_finalize_evm_contract(FinalizeEvmContractParams {
            token: 1,
            input: FinalizeEvmContractInput::CustomStorageSlot,
        })
        .unwrap(),
        build_gossip_priority_bid(GossipPriorityBidParams {
            slot_id: 0,
            ip: "127.0.0.1".to_owned(),
            max_gas: 100,
        })
        .unwrap(),
        build_hip3_liquidator_transfer(Hip3LiquidatorTransferParams {
            dex: "d".to_owned(),
            ntl: 10,
            is_deposit: true,
        })
        .unwrap(),
        build_link_staking_user(LinkStakingUserParams {
            user: ADDR_B.to_owned(),
            is_finalize: false,
        })
        .unwrap(),
        build_modify(ModifyParams {
            oid: OidOrCloid::Oid(2),
            order: sample_order_params(0),
            a: None,
        })
        .unwrap(),
        build_noop(NoopParams {
            nonce: (wall_ms + 100) as u64,
        })
        .unwrap(),
        build_order(OrderRequestParams {
            orders: vec![sample_order_params(0)],
            grouping: None,
            builder: None,
        })
        .unwrap(),
        build_outcome_deploy(OutcomeDeployParams {
            venue: "ab".to_owned(),
            operation: OutcomeDeployOperation::SetSubDeployers(vec![]),
        })
        .unwrap(),
        build_perp_deploy(PerpDeployAction::DisableDex("d".to_owned())).unwrap(),
        build_register_referrer(RegisterReferrerParams {
            code: "REF1".to_owned(),
        })
        .unwrap(),
        build_reserve_request_weight(ReserveRequestWeightParams {
            weight: 10,
            destination: None,
        })
        .unwrap(),
        build_schedule_cancel_at(ScheduleCancelParams { time: None }, wall_ms).unwrap(),
        build_send_asset(SendAssetParams {
            destination: ADDR_B.to_owned(),
            source_dex: "".to_owned(),
            destination_dex: "".to_owned(),
            token: "USDC".to_owned(),
            amount: "1".to_owned(),
            from_sub_account: None,
        })
        .unwrap(),
        build_send_to_evm_with_data(SendToEvmWithDataParams {
            token: "USDC".to_owned(),
            amount: "1".to_owned(),
            source_dex: "".to_owned(),
            destination_recipient: ADDR_B.to_owned(),
            address_encoding: AddressEncoding::Hex,
            destination_chain_id: 1,
            gas_limit: 21000,
            data: "0x".to_owned(),
        })
        .unwrap(),
        build_set_display_name(SetDisplayNameParams {
            display_name: "".to_owned(),
        })
        .unwrap(),
        build_set_referrer(SetReferrerParams {
            code: "REF1".to_owned(),
        })
        .unwrap(),
        build_spot_deploy(SpotDeployAction::DisableQuoteToken { token: 0 }).unwrap(),
        build_spot_send(SpotSendParams {
            destination: ADDR_B.to_owned(),
            token: "USDC".to_owned(),
            amount: "1".to_owned(),
        })
        .unwrap(),
        build_spot_user(SpotUserParams {
            toggle_spot_dusting: ToggleSpotDusting { opt_out: false },
        })
        .unwrap(),
        build_staking_link_disable_trading_user(StakingLinkDisableTradingUserParams {
            trading_user: ADDR_B.to_owned(),
        })
        .unwrap(),
        build_sub_account_modify(SubAccountModifyParams {
            sub_account_user: ADDR_B.to_owned(),
            name: "n".to_owned(),
        })
        .unwrap(),
        build_sub_account_spot_transfer(SubAccountSpotTransferParams {
            sub_account_user: ADDR_B.to_owned(),
            is_deposit: true,
            token: "USDC".to_owned(),
            amount: "1".to_owned(),
        })
        .unwrap(),
        build_sub_account_transfer(SubAccountTransferParams {
            sub_account_user: ADDR_B.to_owned(),
            is_deposit: true,
            usd: 1,
        })
        .unwrap(),
        build_token_delegate(TokenDelegateParams {
            validator: ADDR_B.to_owned(),
            wei: 1,
            is_undelegate: false,
        })
        .unwrap(),
        build_top_up_isolated_only_margin(TopUpIsolatedOnlyMarginParams {
            asset: 0,
            coin: None,
            leverage: "2".to_owned(),
        })
        .unwrap(),
        build_trailing_stop(TrailingStopParams {
            asset: 0,
            coin: None,
            is_buy: true,
            sz: "1".to_owned(),
            reduce_only: false,
            retracement: TrailingStopRetracement::Px { px: "5".to_owned() },
            activation_px: None,
        })
        .unwrap(),
        build_twap_cancel(TwapCancelParams {
            a: 0,
            coin: None,
            t: 1,
        })
        .unwrap(),
        build_twap_order(TwapOrderParams {
            twap: TwapParams {
                a: 0,
                coin: None,
                b: true,
                s: "1".to_owned(),
                r: false,
                m: 5,
                t: false,
            },
            details: None,
        })
        .unwrap(),
        build_update_isolated_margin(UpdateIsolatedMarginParams {
            asset: 0,
            coin: None,
            is_buy: true,
            ntli: 100,
        })
        .unwrap(),
        build_update_leverage(UpdateLeverageParams {
            asset: 0,
            coin: None,
            is_cross: true,
            leverage: 2,
        })
        .unwrap(),
        build_usd_class_transfer(UsdClassTransferParams {
            amount: "1".to_owned(),
            to_perp: true,
        })
        .unwrap(),
        build_usd_send(UsdSendParams {
            destination: ADDR_B.to_owned(),
            amount: "1".to_owned(),
        })
        .unwrap(),
        build_user_dex_abstraction(UserDexAbstractionParams {
            user: ADDR_B.to_owned(),
            enabled: true,
        })
        .unwrap(),
        build_user_outcome(UserOutcomeAction::SplitOutcome {
            outcome: 1,
            amount: "1".to_owned(),
        })
        .unwrap(),
        build_user_portfolio_margin(UserPortfolioMarginParams {
            user: ADDR_B.to_owned(),
            enabled: false,
        })
        .unwrap(),
        build_user_set_abstraction(UserSetAbstractionParams {
            user: ADDR_B.to_owned(),
            abstraction: UserAbstraction::UnifiedAccount,
        })
        .unwrap(),
        build_validator_l1_stream(ValidatorL1StreamParams {
            risk_free_rate: "0.01".to_owned(),
        })
        .unwrap(),
        build_vault_distribute(VaultDistributeParams {
            vault_address: ADDR_B.to_owned(),
            usd: 1,
        })
        .unwrap(),
        build_vault_modify(VaultModifyParams {
            vault_address: ADDR_B.to_owned(),
            allow_deposits: None,
            always_close_on_withdraw: None,
        })
        .unwrap(),
        build_vault_transfer(VaultTransferParams {
            vault_address: ADDR_B.to_owned(),
            is_deposit: true,
            usd: 1,
        })
        .unwrap(),
        build_withdraw3(Withdraw3Params {
            destination: ADDR_B.to_owned(),
            amount: "1".to_owned(),
        })
        .unwrap(),
        // 5 aliases:
        build_staking_deposit(StakingDepositParams { wei: 1 }).unwrap(),
        build_staking_withdraw(StakingWithdrawParams { wei: 1 }).unwrap(),
        build_validator_action(ValidatorAction::Unregister).unwrap(),
        build_validator_signer_action(ValidatorSignerAction::UnjailSelf).unwrap(),
        build_withdraw(WithdrawParams {
            destination: ADDR_B.to_owned(),
            amount: "1".to_owned(),
        })
        .unwrap(),
    ];
    assert_eq!(builders.len(), 67);

    // Bulk L1 action (>= 8 orders) caches BOTH KeccakPrefix checkpoint and pre_serialized_json!
    let bulk_orders: Vec<OrderParams> = (0..10).map(|i| sample_order_params(i)).collect();
    let bulk_action = build_order(OrderRequestParams {
        orders: bulk_orders,
        grouping: Some(OrderGrouping::Na),
        builder: None,
    })
    .unwrap();
    assert!(bulk_action.cached_l1().unwrap().has_prefix_checkpoint());
    assert!(bulk_action.pre_serialized_json().is_some());

    // 3-stage sign -> submit + network mismatch rejection + execute
    let mainnet_transport = MockExchangeTransport::new(false);
    let testnet_transport = MockExchangeTransport::new(true);
    let wallet = unique_wallet(303);
    let (mainnet_client, _rt) =
        client_with_fake_clock(mainnet_transport.clone(), wallet.clone(), wall_ms);
    let (testnet_client, _rt2) =
        client_with_fake_clock(testnet_transport.clone(), wallet.clone(), wall_ms);

    let signed = mainnet_client.sign(&bulk_action, None).await.unwrap();
    assert!(!signed.is_testnet());
    assert!(mainnet_transport.calls().is_empty()); // sign did not post

    // Network mismatch rejected!
    let mismatch = testnet_client.submit(&signed, None).await.unwrap_err();
    assert!(mismatch.to_string().contains("network mismatch"));

    // Valid submit hits pre-serialized `request_raw_json` fast path with exact wire JSON!
    let resp: OrderResponse = mainnet_client.submit_typed(&signed, None).await.unwrap();
    assert_eq!(resp.response.data.statuses.len(), 10);
    assert_eq!(mainnet_transport.raw_json_hits.load(Ordering::Relaxed), 1);
    let last_call = mainnet_transport.calls().pop().unwrap();
    assert_eq!(last_call.endpoint, Endpoint::Exchange);
    assert_eq!(
        last_call.raw_json.as_deref(),
        Some(serde_json::to_string(&last_call.payload).unwrap().as_str())
    );

    // Direct `execute` on bulk CanonicalAction also hits `request_raw_json`!
    let exec_resp: OrderResponse = mainnet_client
        .execute_typed(&bulk_action, None)
        .await
        .unwrap();
    assert_eq!(exec_resp.response.data.statuses.len(), 10);
    assert_eq!(mainnet_transport.raw_json_hits.load(Ordering::Relaxed), 2);

    // `execute_action` on `build_create_vault` injects allocated nonce!
    let cv_action = build_create_vault(CreateVaultParams {
        name: "CanonicalVault".to_owned(),
        description: "Vault built via canonical action".to_owned(),
        initial_usd: MIN_CREATE_VAULT_INITIAL_USD,
    })
    .unwrap();
    mainnet_client.execute(&cv_action, None).await.unwrap();
    let p = mainnet_transport.last_payload();
    assert_eq!(p["action"]["nonce"], p["nonce"]);

    // `warmup`, `prepare_request`, `submit_prepared`
    mainnet_client.warmup().await.unwrap();

    let prepared = mainnet_client
        .prepare_request(|c| async move {
            c.order(OrderRequestParams {
                orders: vec![sample_order_params(0)],
                grouping: None,
                builder: None,
            })
            .await
        })
        .await
        .unwrap();
    assert_eq!(prepared.action["type"], "order");
    let before = mainnet_transport.calls().len();
    let sub_resp: OrderResponse = mainnet_client
        .submit_prepared_typed(&prepared, None)
        .await
        .unwrap();
    assert_eq!(sub_resp.response.data.statuses.len(), 1);
    assert_eq!(mainnet_transport.calls().len(), before + 1);

    // prepare_request rejects 0 requests and >1 requests
    assert!(mainnet_client
        .prepare_request(|_c| async move { Ok::<_, HyperliquidError>(()) })
        .await
        .is_err());
    assert!(mainnet_client
        .prepare_request(|c| async move {
            let _ = c.claim_rewards().await?;
            let _ = c.claim_rewards().await;
            Ok(())
        })
        .await
        .is_err());

    // Raw builder rejects `coin: Some(...)`
    assert!(build_order(OrderRequestParams {
        orders: vec![OrderParams {
            coin: Some("BTC".to_owned()),
            ..sample_order_params(0)
        }],
        grouping: None,
        builder: None,
    })
    .is_err());

    // prepare_request works across every typed response shape (cancel, twapOrder, twapCancel,
    // trailingStop, createSubAccount, createVault) and poisons on leaked post-settle call!
    let prep_cancel = mainnet_client
        .prepare_request(|c| async move {
            c.cancel(CancelParams {
                cancels: vec![CancelItem { a: 0, coin: None, o: 1 }],
                f: None,
            })
            .await
        })
        .await
        .unwrap();
    assert_eq!(prep_cancel.action["type"], "cancel");

    let prep_twap = mainnet_client
        .prepare_request(|c| async move {
            c.twap_order(TwapOrderParams {
                twap: TwapParams {
                    a: 0,
                    coin: None,
                    b: true,
                    s: "1".to_owned(),
                    r: false,
                    m: 10,
                    t: false,
                },
                details: None,
            })
            .await
        })
        .await
        .unwrap();
    assert_eq!(prep_twap.action["type"], "twapOrder");

    let prep_vault = mainnet_client
        .prepare_request(|c| async move {
            c.create_vault(CreateVaultParams {
                name: "PrepVault".to_owned(),
                description: "Prepared vault creation test".to_owned(),
                initial_usd: MIN_CREATE_VAULT_INITIAL_USD,
            })
            .await
        })
        .await
        .unwrap();
    assert_eq!(prep_vault.action["nonce"], prep_vault.nonce);

    // Leaked post-settle attempt against capture client poisons the prepared payload!
    let leaked_client_holder: Arc<Mutex<Option<ExchangeClient>>> = Arc::new(Mutex::new(None));
    let holder_clone = leaked_client_holder.clone();
    let poisoned = mainnet_client
        .prepare_request(move |c| async move {
            *holder_clone.lock() = Some(c.clone());
            c.claim_rewards().await
        })
        .await
        .unwrap();
    let leaked_client = leaked_client_holder.lock().take().unwrap();
    assert!(leaked_client.claim_rewards().await.is_err());
    let submit_err = mainnet_client
        .submit_prepared(&poisoned, None)
        .await
        .unwrap_err();
    assert!(submit_err.to_string().contains("poisoned"));
}

#[tokio::test]
async fn exchange_client_asserts_success_on_api_error_envelopes() {
    let wall_ms = 1_750_000_000_000i64;
    let error_shapes = vec![
        json!({ "status": "err", "response": "Insufficient margin" }),
        json!({
            "status": "ok",
            "response": { "type": "order", "data": { "statuses": [{ "error": "Post only rejected" }] } }
        }),
        json!({
            "status": "ok",
            "response": { "type": "twapOrder", "data": { "status": { "error": "Size too small" } } }
        }),
        json!({
            "status": "ok",
            "response": { "type": "trailingStop", "data": { "error": "Invalid retracement" } }
        }),
    ];

    for (idx, body) in error_shapes.into_iter().enumerate() {
        let body_clone = body.clone();
        let transport = MockExchangeTransport::with_handler(true, move |_| Ok(body_clone.clone()));
        let (client, _) = client_with_fake_clock(transport, unique_wallet(900 + idx as u64), wall_ms);
        let err = client.claim_rewards().await.unwrap_err();
        assert!(
            matches!(err, HyperliquidError::ApiRequest { .. }),
            "expected ApiRequest error for {body}, got {err:?}"
        );
    }
}

/// Remote wallet (not in-process) must never be asked to sign during `warmup()`.
struct RemoteMockWallet {
    inner: PrivateKeyWallet,
    sign_calls: AtomicUsize,
}

impl Wallet for RemoteMockWallet {
    fn address(&self) -> &str {
        self.inner.address()
    }
    fn sign_digest(&self, digest: &[u8; 32]) -> Result<Signature> {
        self.sign_calls.fetch_add(1, Ordering::Relaxed);
        self.inner.sign_digest(digest)
    }
    fn is_in_process(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn warmup_skips_remote_wallets() {
    let remote = Arc::new(RemoteMockWallet {
        inner: PrivateKeyWallet::from_hex(TEST_KEY_1).unwrap(),
        sign_calls: AtomicUsize::new(0),
    });
    let transport = MockExchangeTransport::new(true);
    let client = ExchangeClient::with_wallet(transport, remote.clone());
    client.warmup().await.unwrap();
    assert_eq!(remote.sign_calls.load(Ordering::Relaxed), 0);
}

// ============================================================================
// 5. Concurrent Dispatch: Ordered vs Bounded
// ============================================================================

/// Transport that holds every request open until a shared release gate fires, recording exact
/// arrival order of nonces on the wire.
struct GatedTransport {
    is_testnet: bool,
    arrived_nonces: Mutex<Vec<u64>>,
    in_flight: AtomicUsize,
    max_concurrent: AtomicUsize,
    gate: Notify,
    arrival_notify: Notify,
    released: AtomicBool,
    per_nonce_release: Mutex<std::collections::HashMap<u64, Arc<Notify>>>,
}

impl GatedTransport {
    fn new(is_testnet: bool) -> Arc<Self> {
        Arc::new(Self {
            is_testnet,
            arrived_nonces: Mutex::new(Vec::new()),
            in_flight: AtomicUsize::new(0),
            max_concurrent: AtomicUsize::new(0),
            gate: Notify::new(),
            arrival_notify: Notify::new(),
            released: AtomicBool::new(false),
            per_nonce_release: Mutex::new(std::collections::HashMap::new()),
        })
    }

    fn release_all(&self) {
        self.released.store(true, Ordering::Release);
        self.gate.notify_waiters();
    }

    fn set_nonce_gate(&self, nonce: u64, notify: Arc<Notify>) {
        self.per_nonce_release.lock().insert(nonce, notify);
    }

    async fn wait_arrivals(&self, expected: usize) {
        loop {
            let notified = self.arrival_notify.notified();
            if self.arrived_nonces.lock().len() >= expected {
                return;
            }
            tokio::time::timeout(Duration::from_secs(5), notified)
                .await
                .expect("timed out waiting for transport arrivals");
        }
    }
}

#[async_trait]
impl RequestTransport for GatedTransport {
    fn is_testnet(&self) -> bool {
        self.is_testnet
    }

    async fn request(
        &self,
        _endpoint: Endpoint,
        payload: &Value,
        _cancel: Option<CancellationToken>,
    ) -> Result<Value> {
        let nonce = payload["nonce"].as_u64().unwrap();
        self.arrived_nonces.lock().push(nonce);
        let cur = self.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
        self.max_concurrent.fetch_max(cur, Ordering::AcqRel);
        self.arrival_notify.notify_waiters();

        let specific = self.per_nonce_release.lock().get(&nonce).cloned();
        if let Some(n) = specific {
            n.notified().await;
        } else {
            let notified = self.gate.notified();
            if !self.released.load(Ordering::Acquire) {
                notified.await;
            }
        }

        self.in_flight.fetch_sub(1, Ordering::AcqRel);
        Ok(MockExchangeTransport::default_ok_response(payload))
    }
}

#[tokio::test]
async fn ordered_dispatch_100_concurrent_orders_overlap_and_preserve_nonce_order() {
    let transport = GatedTransport::new(false);
    let wallet = unique_wallet(404);
    let wall_ms = 1_750_000_000_000i64;
    let (client, _rt) = client_with_fake_clock(transport.clone(), wallet, wall_ms);

    let handles: Vec<_> = (0..100)
        .map(|i| {
            let c = client.clone();
            tokio::spawn(async move {
                c.order(OrderRequestParams {
                    orders: vec![OrderParams {
                        a: 0,
                        coin: None,
                        b: true,
                        p: format!("{}", 30000 + i),
                        s: "0.01".to_owned(),
                        r: false,
                        t: OrderType::Limit { tif: Tif::Gtc },
                        c: None,
                    }],
                    grouping: None,
                    builder: None,
                })
                .await
            })
        })
        .collect();

    // Wait deterministically until all 100 orders have arrived at transport simultaneously.
    transport.wait_arrivals(100).await;
    assert_eq!(transport.arrived_nonces.lock().len(), 100);
    assert_eq!(transport.max_concurrent.load(Ordering::Acquire), 100);

    // Verify strict ascending nonce order on wire!
    let nonces = transport.arrived_nonces.lock().clone();
    for w in nonces.windows(2) {
        assert!(w[0] < w[1], "Ordered dispatch violated: {} >= {}", w[0], w[1]);
    }

    transport.release_all();
    for h in handles {
        h.await.unwrap().unwrap();
    }
}

/// Wallet whose first `sign_digest` call blocks on a barrier/flag (simulating a slow HSM/RPC sign)
/// on a background thread? Even simpler: we test bounded overtaking directly by controlling
/// transport settlement + policy enforcement!
#[tokio::test(start_paused = true)]
async fn bounded_dispatch_overtaking_limit_and_policy_isolation() {
    // Policy validation
    assert!(DispatchPolicy::Bounded {
        max_overtakes: 100,
        max_pending: 10
    }
    .validate()
    .is_err());
    assert!(DispatchPolicy::Bounded {
        max_overtakes: 0,
        max_pending: 0
    }
    .validate()
    .is_err());

    let transport = GatedTransport::new(false);
    let wallet = unique_wallet(505);
    let wall_ms = 1_750_000_000_000i64;
    let rt = Arc::new(FakeRuntime::new(wall_ms));
    let nm = Arc::new(NonceManager::with_config(1000, rt.clone()));

    let bounded_cfg = ExchangeConfig::new(transport.clone(), ExchangeSigner::Single(wallet.clone()))
        .with_dispatch_policy(DispatchPolicy::Bounded {
            max_overtakes: 2,
            max_pending: 5,
        })
        .with_runtime(rt.clone())
        .with_nonce_manager(nm.clone());
    let bounded_client = ExchangeClient::new(bounded_cfg.clone()).unwrap();

    // Detached sign / prepare_request rejected in bounded mode
    let action = build_claim_rewards().unwrap();
    assert!(bounded_client.sign(&action, None).await.is_err());
    assert!(bounded_client
        .prepare_request(|c| async move { c.claim_rewards().await })
        .await
        .is_err());

    // Gate nonce #1 so it stays in-flight; send 4 requests total (#1, #2, #3, #4).
    // With max_overtakes = 2:
    // - #1 dispatches (in-flight, credit=2)
    // - #2 dispatches, overtakes #1 (credit of #1 -> 1)
    // - #3 dispatches, overtakes #1 (credit of #1 -> 0) and #2 (credit of #2 -> 1)
    // - #4 MUST WAIT because #1 has credit == 0, even if #2 and #3 complete!
    let n1 = wall_ms as u64;
    let n1_gate = Arc::new(Notify::new());
    let n2_gate = Arc::new(Notify::new());
    let n3_gate = Arc::new(Notify::new());
    let n4_gate = Arc::new(Notify::new());
    transport.set_nonce_gate(n1, n1_gate.clone());
    transport.set_nonce_gate(n1 + 1, n2_gate.clone());
    transport.set_nonce_gate(n1 + 2, n3_gate.clone());
    transport.set_nonce_gate(n1 + 3, n4_gate.clone());

    let h1 = {
        let c = bounded_client.clone();
        tokio::spawn(async move { c.claim_rewards().await })
    };
    transport.wait_arrivals(1).await;
    let h2 = {
        let c = bounded_client.clone();
        tokio::spawn(async move { c.claim_rewards().await })
    };
    transport.wait_arrivals(2).await;
    let h3 = {
        let c = bounded_client.clone();
        tokio::spawn(async move { c.claim_rewards().await })
    };
    transport.wait_arrivals(3).await;

    // All 3 (#1, #2, #3) reached transport.
    assert_eq!(transport.arrived_nonces.lock().len(), 3);

    // Mixing Ordered client on the SAME active key must be rejected!
    let ordered_client = ExchangeClient::new(
        ExchangeConfig::new(transport.clone(), ExchangeSigner::Single(wallet.clone()))
            .with_dispatch_policy(DispatchPolicy::Ordered)
            .with_runtime(rt.clone())
            .with_nonce_manager(nm.clone()),
    )
    .unwrap();
    let mix_err = ordered_client.claim_rewards().await.unwrap_err();
    assert!(mix_err.to_string().contains("same bounded dispatch policy"));

    // Mismatched bounded limits on same active key must be rejected!
    let mismatch_client = ExchangeClient::new(
        ExchangeConfig::new(transport.clone(), ExchangeSigner::Single(wallet.clone()))
            .with_dispatch_policy(DispatchPolicy::Bounded {
                max_overtakes: 5,
                max_pending: 5,
            })
            .with_runtime(rt.clone())
            .with_nonce_manager(nm.clone()),
    )
    .unwrap();
    assert!(mismatch_client.claim_rewards().await.is_err());

    // Launch #4 — must block behind #1 (credit == 0)!
    let h4 = {
        let c = bounded_client.clone();
        tokio::spawn(async move { c.claim_rewards().await })
    };
    // Under start_paused=true, a 1ms virtual sleep drains h4 until it parks in the bounded queue.
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(
        transport.arrived_nonces.lock().len(),
        3,
        "#4 must be held while #1 has 0 overtake credit"
    );

    // Even after #2 and #3 complete their responses, #4 MUST STILL WAIT because #1 hasn't settled!
    n2_gate.notify_one();
    n3_gate.notify_one();
    h2.await.unwrap().unwrap();
    h3.await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(
        transport.arrived_nonces.lock().len(),
        3,
        "cumulative overtake bound must hold until #1 settles"
    );

    // Release #1 -> #1 settles -> #4 immediately drains to transport!
    n1_gate.notify_one();
    h1.await.unwrap().unwrap();
    transport.wait_arrivals(4).await;
    assert_eq!(transport.arrived_nonces.lock().len(), 4);
    n4_gate.notify_one();
    h4.await.unwrap().unwrap();
}

// ============================================================================
// 6. OrderBatcher: Partitioning, 1000-Order Burst + Aborts, Partial Errors, Flush, Close
// ============================================================================

#[tokio::test]
async fn order_batcher_partitioning_and_validation() {
    let transport = MockExchangeTransport::new(false);
    let wallet = unique_wallet(606);
    let wall_ms = 1_750_000_000_000i64;
    let rt = Arc::new(FakeRuntime::new(wall_ms));
    let nm = Arc::new(NonceManager::with_config(1000, rt.clone()));
    let cfg = ExchangeConfig::new(transport.clone(), ExchangeSigner::Single(wallet))
        .with_runtime(rt.clone())
        .with_nonce_manager(nm);

    // Invalid limits rejected
    assert!(OrderBatcher::new(
        cfg.clone(),
        OrderBatcherOptions {
            max_queue_size: 0,
            ..Default::default()
        }
    )
    .is_err());

    let batcher = create_order_batcher(
        cfg,
        OrderBatcherOptions {
            max_queue_size: 100,
            max_batch_size: 50,
            flush_interval_ms: 5_000, // manual flush
            runtime: rt.clone(),
        },
    )
    .unwrap();

    // Rejects NormalTpsl & PositionTpsl
    assert!(batcher
        .enqueue(
            sample_order_wire(0, Tif::Gtc, false),
            EnqueueOrderOptions {
                grouping: Some(OrderGrouping::NormalTpsl),
                ..Default::default()
            }
        )
        .await
        .is_err());
    assert!(batcher
        .enqueue(
            sample_order_wire(0, Tif::Gtc, false),
            EnqueueOrderOptions {
                grouping: Some(OrderGrouping::PositionTpsl),
                ..Default::default()
            }
        )
        .await
        .is_err());

    // Partitioning:
    // - Gtc & Ioc (na, no vault) -> SAME "other" batch (2 orders)
    // - Alo (na, no vault) -> separate "alo" batch (1 order)
    // - Gtc (na, vault ADDR_B) -> separate vault batch (1 order)
    // - Priority { p: 10 } Ioc reduce_only=false vs reduce_only=true -> TWO separate batches!
    let f1 = batcher.enqueue(sample_order_wire(0, Tif::Gtc, false), Default::default());
    let f2 = batcher.enqueue(sample_order_wire(1, Tif::Ioc, false), Default::default());
    let f3 = batcher.enqueue(sample_order_wire(2, Tif::Alo, false), Default::default());
    let f4 = batcher.enqueue(
        sample_order_wire(3, Tif::Gtc, false),
        EnqueueOrderOptions {
            vault_address: Some(ADDR_B.to_owned()),
            ..Default::default()
        },
    );
    let f5 = batcher.enqueue(
        sample_order_wire(4, Tif::Ioc, false),
        EnqueueOrderOptions {
            grouping: Some(OrderGrouping::Priority { p: 10 }),
            ..Default::default()
        },
    );
    let f6 = batcher.enqueue(
        sample_order_wire(5, Tif::Ioc, true),
        EnqueueOrderOptions {
            grouping: Some(OrderGrouping::Priority { p: 10 }),
            ..Default::default()
        },
    );

    assert_eq!(batcher.pending(), 6);
    batcher.flush().await;
    assert_eq!(batcher.pending(), 0);

    for f in [f1, f2, f3, f4, f5, f6] {
        assert!(matches!(f.await.unwrap(), OrderStatus::Resting { .. }));
    }

    let calls = transport.calls();
    assert_eq!(calls.len(), 5, "expected 5 distinct partitioned batches");
    assert_eq!(calls[0].payload["action"]["orders"].as_array().unwrap().len(), 2);
    assert_eq!(calls[1].payload["action"]["orders"].as_array().unwrap().len(), 1);
    assert_eq!(calls[2].payload["vaultAddress"], ADDR_B);
    assert_eq!(calls[3].payload["action"]["grouping"], json!({ "p": 10 }));
    assert_eq!(calls[4].payload["action"]["grouping"], json!({ "p": 10 }));
}

#[tokio::test]
async fn order_batcher_partial_errors_and_expired_before_dispatch() {
    let wall_ms = 1_750_000_000_000i64;
    let rt = Arc::new(FakeRuntime::new(wall_ms));
    let nm = Arc::new(NonceManager::with_config(1000, rt.clone()));

    let transport = MockExchangeTransport::with_handler(false, |_payload| {
        Ok(json!({
            "status": "ok",
            "response": {
                "type": "order",
                "data": {
                    "statuses": [
                        { "resting": { "oid": 101 } },
                        { "error": "Insufficient margin" },
                        { "filled": { "totalSz": "0.1", "avgPx": "30000", "oid": 102 } },
                        "waitingForFill",
                        "waitingForTrigger"
                    ]
                }
            }
        }))
    });

    let cfg = ExchangeConfig::new(transport, ExchangeSigner::Single(unique_wallet(707)))
        .with_runtime(rt.clone())
        .with_nonce_manager(nm);
    let batcher = OrderBatcher::new(
        cfg,
        OrderBatcherOptions {
            max_queue_size: 100,
            max_batch_size: 10,
            flush_interval_ms: 5_000,
            runtime: rt.clone(),
        },
    )
    .unwrap();

    let futs: Vec<_> = (0..5)
        .map(|i| batcher.enqueue(sample_order_wire(i, Tif::Gtc, false), Default::default()))
        .collect();
    batcher.flush().await;
    let results = join_all(futs).await;

    assert_eq!(
        results[0].as_ref().unwrap(),
        &OrderStatus::Resting {
            oid: 101,
            cloid: None
        }
    );
    assert_eq!(
        results[1].as_ref().unwrap(),
        &OrderStatus::Error {
            error: "Insufficient margin".to_owned()
        }
    );
    assert_eq!(
        results[2].as_ref().unwrap(),
        &OrderStatus::Filled {
            total_sz: "0.1".to_owned(),
            avg_px: "30000".to_owned(),
            oid: 102,
            cloid: None
        }
    );
    assert_eq!(results[3].as_ref().unwrap(), &OrderStatus::WaitingForFill);
    assert_eq!(results[4].as_ref().unwrap(), &OrderStatus::WaitingForTrigger);

    // Static expires_after that expires while queued fails before dispatch!
    let exp_fut = batcher.enqueue(
        sample_order_wire(0, Tif::Gtc, false),
        EnqueueOrderOptions {
            expires_after: Some((wall_ms + 500) as u64),
            ..Default::default()
        },
    );
    rt.advance_ms(600.0);
    batcher.flush().await;
    let err = exp_fut.await.unwrap_err();
    assert!(err.to_string().contains("expired before dispatch"));
}

#[tokio::test]
async fn order_batcher_1000_order_burst_aborts_and_close_modes() {
    let wall_ms = 1_750_000_000_000i64;
    let rt = Arc::new(FakeRuntime::new(wall_ms));
    let nm = Arc::new(NonceManager::with_config(1000, rt.clone()));
    let transport = MockExchangeTransport::new(false);

    let cfg = ExchangeConfig::new(transport.clone(), ExchangeSigner::Single(unique_wallet(808)))
        .with_runtime(rt.clone())
        .with_nonce_manager(nm);
    let batcher = OrderBatcher::new(
        cfg,
        OrderBatcherOptions {
            max_queue_size: 1_000,
            max_batch_size: 100,
            flush_interval_ms: 5_000,
            runtime: rt.clone(),
        },
    )
    .unwrap();

    // Test pre-dispatch abort frees capacity immediately
    let pre_cancel = CancellationToken::new();
    let cancelled_fut = batcher.enqueue(
        sample_order_wire(0, Tif::Gtc, false),
        EnqueueOrderOptions {
            cancel: Some(pre_cancel.clone()),
            ..Default::default()
        },
    );
    assert_eq!(batcher.pending(), 1);
    pre_cancel.cancel();
    assert!(cancelled_fut.await.unwrap_err().is_aborted());
    assert_eq!(batcher.pending(), 0);

    // Enqueue 1000 orders -> hits max_batch_size=100 ten times automatically!
    let futs: Vec<_> = (0..1_000)
        .map(|i| batcher.enqueue(sample_order_wire(i % 5, Tif::Gtc, false), Default::default()))
        .collect();
    batcher.flush().await;
    let outcomes = join_all(futs).await;
    assert_eq!(outcomes.len(), 1_000);
    assert!(outcomes.iter().all(Result::is_ok));
    assert_eq!(transport.calls().len(), 10);
    assert_eq!(batcher.pending(), 0);

    // Test close(drain: true) drains queued order and rejects subsequent enqueues
    let f_drain = batcher.enqueue(sample_order_wire(0, Tif::Gtc, false), Default::default());
    batcher.close(true).await;
    assert!(f_drain.await.is_ok());
    assert!(batcher
        .enqueue(sample_order_wire(0, Tif::Gtc, false), Default::default())
        .await
        .is_err());

    // Test post-dispatch cancel retains capacity until settlement, and close(drain: false) aborts
    let gated = GatedTransport::new(false);
    let cfg2 = ExchangeConfig::new(gated.clone(), ExchangeSigner::Single(unique_wallet(809)))
        .with_runtime(rt.clone())
        .with_nonce_manager(Arc::new(NonceManager::with_config(1000, rt.clone())));
    let b2 = OrderBatcher::new(
        cfg2,
        OrderBatcherOptions {
            max_queue_size: 10,
            max_batch_size: 2,
            flush_interval_ms: 5_000,
            runtime: rt.clone(),
        },
    )
    .unwrap();

    let post_cancel = CancellationToken::new();
    let p1 = b2.enqueue(
        sample_order_wire(0, Tif::Gtc, false),
        EnqueueOrderOptions {
            cancel: Some(post_cancel.clone()),
            ..Default::default()
        },
    );
    let p2 = b2.enqueue(sample_order_wire(1, Tif::Gtc, false), Default::default());
    // Both dispatched immediately when hitting max_batch_size = 2!
    gated.wait_arrivals(1).await;
    post_cancel.cancel();
    assert!(p1.await.unwrap_err().is_aborted());
    // Capacity MUST still be retained (2) because the in-flight batch hasn't settled yet!
    assert_eq!(b2.pending(), 2);

    // close(false) immediately aborts p2 and drops pending to 0!
    b2.close(false).await;
    assert_eq!(b2.pending(), 0);
    assert!(p2
        .await
        .unwrap_err()
        .to_string()
        .contains("Order batcher closed"));
    gated.release_all();
}

#[test]
fn perp_deploy_0_16_variants_match_ts_l1_action_hashes() {
    use hyperliquid::create_l1_action_hash_hex;
    const NONCE: u64 = 1_700_000_000_000;
    let cases = [
        (
            "setFeeTrialsDisabled",
            PerpDeployAction::SetFeeTrialsDisabled {
                dex: "xyz".to_owned(),
                disabled: true,
            },
            "0xeb1ba5fe79dd32c89f2c6b1370c54a3be1e973d62e118b3ca8cbd2c98491f54a",
        ),
        (
            "setFundingPremiumFormulas",
            PerpDeployAction::SetFundingPremiumFormulas(vec![
                ("xyz:A".to_owned(), PerpFundingPremiumFormula::S),
                ("xyz:B".to_owned(), PerpFundingPremiumFormula::M),
            ]),
            "0x0dd16a47fd5665d14b7d85c3ac55023b61cdc709e707e65ecb826b775c8368c6",
        ),
        (
            "setExternalPerpPxBounds",
            PerpDeployAction::SetExternalPerpPxBounds(vec![
                ("xyz:A".to_owned(), Some("0.05".to_owned())),
                ("xyz:B".to_owned(), None),
            ]),
            "0x09018926005d03be38e3fe1cf3edf757578f58b218e12365ddf8e003989fc8af",
        ),
        (
            "registerAsset2StarSchema",
            PerpDeployAction::RegisterAsset2 {
                max_gas: None,
                asset_request: PerpRegisterAsset2Request {
                    coin: "test:BTC".to_owned(),
                    sz_decimals: 3,
                    oracle_px: "100".to_owned(),
                    margin_table_id: 1,
                    margin_mode: PerpMarginMode::Normal,
                },
                dex: "test".to_owned(),
                schema: Some(PerpDeploySchema {
                    full_name: "Test".to_owned(),
                    collateral_token: 0,
                    oracle_updater: None,
                    is_star: None,
                    star_schema: Some(Some(Hip3StarSchemaInput {
                        block_portfolio_margin: true,
                    })),
                }),
            },
            "0x0c3a74e9f97d88b5e0ebc0272d42b5ed2a704b6e215daa2e913bbe063966056f",
        ),
        (
            "registerAssetNullStarSchema",
            PerpDeployAction::RegisterAsset {
                max_gas: None,
                asset_request: PerpRegisterAssetRequest {
                    coin: "test:BTC".to_owned(),
                    sz_decimals: 3,
                    oracle_px: "100".to_owned(),
                    margin_table_id: 1,
                    only_isolated: false,
                },
                dex: "test".to_owned(),
                schema: Some(PerpDeploySchema {
                    full_name: "Test".to_owned(),
                    collateral_token: 0,
                    oracle_updater: None,
                    is_star: None,
                    star_schema: Some(None),
                }),
            },
            "0xc74bc69a04d2c43b042df695520dcb86309bc89df19bb862f123c457c696e04a",
        ),
        (
            "starBlockPortfolioMargin",
            PerpDeployAction::Star {
                dex: "xyz".to_owned(),
                operation: PerpDeployStarOperation::BlockPortfolioMargin(true),
            },
            "0xcf9e682cc93b9e6084dc741a772e8a24067c876aa129ca84b998169b0bdd0d0d",
        ),
        (
            "setSubDeployersBlockPm",
            PerpDeployAction::SetSubDeployers {
                dex: "xyz".to_owned(),
                sub_deployers: vec![PerpSubDeployer {
                    variant: PerpSubDeployerVariant::Hip3Star(
                        Hip3StarSubDeployerVariant::BlockPortfolioMargin,
                    ),
                    user: "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
                    allowed: true,
                }],
            },
            "0xe91de105075a96318f7ee78ce90916ead43d20553febb6a80f2e1921d327fdbb",
        ),
    ];

    for (name, action, expected_hash) in cases {
        let canonical = build_perp_deploy(action).expect(name);
        let hash = create_l1_action_hash_hex(canonical.payload(), NONCE, None, None).expect(name);
        assert_eq!(hash, expected_hash, "TS/Rust L1 hash mismatch for {name}");
    }
}
