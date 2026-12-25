//! Byte-for-byte cryptographic parity tests pinning `hyperliquid::signing` against every golden
//! vector in `@bloxwap/hyperliquid`.

use hyperliquid::signing::keccak::{
    keccak256, KeccakPrefix, AGENT_TYPEHASH, DOMAIN_VERSION_HASH, EIP712_DOMAIN_TYPEHASH,
    HYPERLIQUID_CHAIN_HASH_MAINNET, HYPERLIQUID_CHAIN_HASH_TESTNET, KECCAK256_EMPTY,
    L1_DOMAIN_SEPARATOR, MULTI_SIG_DOMAIN_NAME_HASH, SEND_MULTI_SIG_TYPEHASH, SOURCE_HASH_MAINNET,
    SOURCE_HASH_TESTNET,
};
use hyperliquid::signing::l1::{
    create_l1_action_hash_bytes, create_l1_action_hash_hex, create_l1_agent_digest_bytes,
    create_l1_agent_digest_hex, sign_l1_action, sign_l1_action_async, CachedL1Action,
    CHECKPOINT_MIN_BYTES,
};
use hyperliquid::signing::msgpack::{encode_l1_to_vec, MsgpackWriter};
use hyperliquid::signing::multi_sig::{
    create_multi_sig_digest_hex, sign_multi_sig_l1, sign_multi_sig_user_signed,
};
use hyperliquid::signing::nonce::{
    assert_expires_after_window, assert_nonce_window, NonceManager, NONCE_MAX_AGE_MS,
    NONCE_MAX_LEAD_MS, PRUNE_INTERVAL_MS,
};
use hyperliquid::signing::user_signed::{
    create_user_signed_digest_hex, sign_user_signed_action, validate_user_signed_spec, Eip712Field,
    Eip712TypeSpec,
};
use hyperliquid::signing::wallet::{
    is_valid_eip55_checksum, to_eip55_checksum, verify_secp256k1_kat, warmup_signing,
    PrivateKeyWallet, Wallet,
};
use hyperliquid::{
    bytes32_to_hex0x, decode_hex_fixed, FakeRuntime, HyperliquidError, Result, Signature,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const WELL_KNOWN_KEY: &str = "0x822e9959e022b78423eb653a62ea0020cd283e71a2a8133a6ff2aeffaf373cff";
const WELL_KNOWN_ADDR: &str = "0xe5ca49fb3bd9a581f0d1ef9cb5d7177da08bf901";
const CURVE_ORDER: &str = "0xfffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141";

const VAULT: &str = "0x1234567890123456789012345678901234567890";
const NONCE_SMALL: u64 = 1_234_567_890;
const NONCE_TS: u64 = 1_700_000_000_000;
const EXPIRES_TS: u64 = 1_700_000_005_000;

fn l1_order_action() -> Value {
    json!({
        "type": "order",
        "orders": [
            {
                "a": 0,
                "b": true,
                "p": "30000",
                "s": "0.1",
                "r": false,
                "t": { "limit": { "tif": "Gtc" } }
            }
        ],
        "grouping": "na"
    })
}

fn msgpack_order_action() -> Value {
    json!({
        "type": "order",
        "orders": [
            {
                "a": 0,
                "b": true,
                "p": "30000",
                "s": "0.001",
                "r": false,
                "t": { "limit": { "tif": "Gtc" } }
            }
        ],
        "grouping": "na"
    })
}

fn order_with_cloid_action() -> Value {
    json!({
        "type": "order",
        "orders": [
            {
                "a": 0,
                "b": true,
                "p": "30000",
                "s": "0.001",
                "r": false,
                "t": { "limit": { "tif": "Gtc" } },
                "c": "0x1234567890abcdef1234567890abcdef"
            }
        ],
        "grouping": "na"
    })
}

// ============================================================
// 1. Keccak & EIP-712 Constants + Resumable Prefix
// ============================================================

#[test]
fn keccak_and_eip712_constants_match_pins_and_rederivation() {
    assert_eq!(
        bytes32_to_hex0x(&KECCAK256_EMPTY),
        "0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
    );
    assert_eq!(KECCAK256_EMPTY, keccak256(b""));

    assert_eq!(
        bytes32_to_hex0x(&EIP712_DOMAIN_TYPEHASH),
        "0x8b73c3c69bb8fe3d512ecc4cf759cc79239f7b179b0ffacaa9a75d522b39400f"
    );
    assert_eq!(
        EIP712_DOMAIN_TYPEHASH,
        keccak256(
            b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)"
        )
    );

    assert_eq!(
        bytes32_to_hex0x(&DOMAIN_VERSION_HASH),
        "0xc89efdaa54c0f20c7adf612882df0950f5a951637e0307cdcb4c672f298b8bc6"
    );
    assert_eq!(DOMAIN_VERSION_HASH, keccak256(b"1"));

    assert_eq!(
        bytes32_to_hex0x(&L1_DOMAIN_SEPARATOR),
        "0xd79297fcdf2ffcd4ae223d01edaa2ba214ff8f401d7c9300d995d17c82aa4040"
    );
    // Re-derive L1_DOMAIN_SEPARATOR from scratch
    let mut l1_dom = [0u8; 160];
    l1_dom[0..32].copy_from_slice(&EIP712_DOMAIN_TYPEHASH);
    l1_dom[32..64].copy_from_slice(&keccak256(b"Exchange"));
    l1_dom[64..96].copy_from_slice(&DOMAIN_VERSION_HASH);
    l1_dom[120..128].copy_from_slice(&1337u64.to_be_bytes());
    assert_eq!(L1_DOMAIN_SEPARATOR, keccak256(&l1_dom));

    assert_eq!(
        bytes32_to_hex0x(&AGENT_TYPEHASH),
        "0x26f05c2f7239b6983075e58321292d77b3aa173d19b27257ac96ab362570f508"
    );
    assert_eq!(
        AGENT_TYPEHASH,
        keccak256(b"Agent(string source,bytes32 connectionId)")
    );

    assert_eq!(
        bytes32_to_hex0x(&SOURCE_HASH_MAINNET),
        "0x3ac225168df54212a25c1c01fd35bebfea408fdac2e31ddd6f80a4bbf9a5f1cb"
    );
    assert_eq!(SOURCE_HASH_MAINNET, keccak256(b"a"));

    assert_eq!(
        bytes32_to_hex0x(&SOURCE_HASH_TESTNET),
        "0xb5553de315e0edf504d9150af82dafa5c4667fa618ed0a6f19c69b41166c5510"
    );
    assert_eq!(SOURCE_HASH_TESTNET, keccak256(b"b"));

    assert_eq!(
        bytes32_to_hex0x(&SEND_MULTI_SIG_TYPEHASH),
        "0x550fbfa3eb8691c744dccee20fce8ca1bd0f0fb319fdbde7fc68dd16bde14214"
    );
    assert_eq!(
        SEND_MULTI_SIG_TYPEHASH,
        keccak256(
            b"HyperliquidTransaction:SendMultiSig(string hyperliquidChain,bytes32 multiSigActionHash,uint64 nonce)"
        )
    );

    assert_eq!(
        bytes32_to_hex0x(&MULTI_SIG_DOMAIN_NAME_HASH),
        "0xd62ecaba1acbb226fb1e4a55c35578def65215fb7124eae9b354f5c086ced52f"
    );
    assert_eq!(
        MULTI_SIG_DOMAIN_NAME_HASH,
        keccak256(b"HyperliquidSignTransaction")
    );

    assert_eq!(
        bytes32_to_hex0x(&HYPERLIQUID_CHAIN_HASH_MAINNET),
        "0x8d646f556e5d9d6f1edcf7a39b77f5ac253776eb34efcfd688aacbee518efc26"
    );
    assert_eq!(HYPERLIQUID_CHAIN_HASH_MAINNET, keccak256(b"Mainnet"));

    assert_eq!(
        bytes32_to_hex0x(&HYPERLIQUID_CHAIN_HASH_TESTNET),
        "0x8afeb2efbce9049d0c9bb8cb99898193148e2effc2394786b9a6521ed70d8b83"
    );
    assert_eq!(HYPERLIQUID_CHAIN_HASH_TESTNET, keccak256(b"Testnet"));
}

#[test]
fn keccak_prefix_matches_one_shot_across_rate_boundaries() {
    for &len in &[0usize, 1, 127, 128, 135, 136, 137, 255, 256, 271, 272, 273, 4096] {
        let prefix: Vec<u8> = (0..len).map(|i| ((i * 13 + len) & 0xff) as u8).collect();
        let mut kp = KeccakPrefix::new();
        kp.update(&prefix);

        for &tail_len in &[0usize, 1, 9, 29, 38, 135, 136, 137] {
            let tail: Vec<u8> = (0..tail_len)
                .map(|i| ((i * 17 + tail_len) & 0xff) as u8)
                .collect();
            let mut combined = prefix.clone();
            combined.extend_from_slice(&tail);
            let expected = keccak256(&combined);
            assert_eq!(
                kp.finalize_with_suffix(&tail),
                expected,
                "prefix={len}, tail={tail_len}"
            );
        }
    }
}

// ============================================================
// 2. secp256k1 KAT, PrivateKeyWallet, EIP-55, Warmup
// ============================================================

#[test]
fn secp256k1_kat_and_wallet_validation() {
    verify_secp256k1_kat().expect("KAT must pass");

    let wallet = PrivateKeyWallet::from_hex(WELL_KNOWN_KEY).unwrap();
    assert_eq!(wallet.address(), WELL_KNOWN_ADDR);
    assert_eq!(wallet.chain_id(), "0x1");
    assert!(wallet.is_in_process());

    // EIP-55 checksum verification (well-known EIP-55 vectors + our wallet address)
    assert!(is_valid_eip55_checksum(wallet.address_checksum()));
    assert_eq!(wallet.address_checksum().to_ascii_lowercase(), WELL_KNOWN_ADDR);
    let eip55_vec = decode_hex_fixed::<20>("0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed").unwrap();
    assert_eq!(
        to_eip55_checksum(&eip55_vec),
        "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"
    );
    assert!(is_valid_eip55_checksum(
        "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"
    ));
    assert!(!is_valid_eip55_checksum(
        "0x5aaeb6053F3E94C9b9A09f33669435E7Ef1BeAed"
    ));

    // Exact KAT digest signature
    let sig = wallet.sign_digest(&[0x07u8; 32]).unwrap();
    assert_eq!(
        sig,
        Signature {
            r: "0x0679e17743b3bc599274a8fac074deaa1eb696b6224984f4142a759d81ee6e6d".to_owned(),
            s: "0x7065f593377652847b9730aa9e2bc2dfe0e1de8bdbdef9bf6ca9c2ac8ded0cf2".to_owned(),
            v: 27,
        }
    );

    // Debug output must NEVER leak key material
    let dbg = format!("{wallet:?}");
    assert!(!dbg.contains(&WELL_KNOWN_KEY[2..]));
    assert!(dbg.contains(WELL_KNOWN_ADDR));

    // Malformed private keys rejected without echoing secret
    for bad in [
        "0x1234",
        &WELL_KNOWN_KEY[2..],
        &format!("{WELL_KNOWN_KEY}ff"),
        "0xZZ34567890abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    ] {
        let err = PrivateKeyWallet::from_hex(bad).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("32-byte hex private key"), "msg={msg}");
        assert!(!msg.contains(bad), "error echoed secret key: {msg}");
    }

    // Out-of-range scalars rejected
    let zero_key = format!("0x{}", "00".repeat(32));
    assert!(PrivateKeyWallet::from_hex(&zero_key)
        .unwrap_err()
        .to_string()
        .contains("secp256k1 scalar range"));
    assert!(PrivateKeyWallet::from_hex(CURVE_ORDER)
        .unwrap_err()
        .to_string()
        .contains("secp256k1 scalar range"));
}

#[test]
fn warmup_signing_signs_only_in_process_wallets() {
    struct CountingWallet {
        inner: PrivateKeyWallet,
        in_process: bool,
        calls: AtomicUsize,
    }
    impl Wallet for CountingWallet {
        fn address(&self) -> &str {
            self.inner.address()
        }
        fn sign_digest(&self, digest: &[u8; 32]) -> Result<Signature> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.inner.sign_digest(digest)
        }
        fn is_in_process(&self) -> bool {
            self.in_process
        }
    }

    let local = CountingWallet {
        inner: PrivateKeyWallet::from_hex(WELL_KNOWN_KEY).unwrap(),
        in_process: true,
        calls: AtomicUsize::new(0),
    };
    let remote = CountingWallet {
        inner: PrivateKeyWallet::from_hex(WELL_KNOWN_KEY).unwrap(),
        in_process: false,
        calls: AtomicUsize::new(0),
    };

    warmup_signing(&[&local, &remote]).unwrap();
    assert_eq!(local.calls.load(Ordering::SeqCst), 3);
    assert_eq!(remote.calls.load(Ordering::SeqCst), 0);
}

// ============================================================
// 3. L1 Action Hash & Signature Vectors (mod.test.ts)
// ============================================================

#[test]
fn l1_action_hashes_and_signatures_match_ts_vectors() {
    let action = l1_order_action();
    assert_eq!(
        create_l1_action_hash_hex(&action, NONCE_SMALL, None, None).unwrap(),
        "0x25367e0dba84351148288c2233cd6130ed6cec5967ded0c0b7334f36f957cc90"
    );
    assert_eq!(
        create_l1_action_hash_hex(&action, NONCE_SMALL, Some(VAULT), None).unwrap(),
        "0x214e2ea3270981b6fd18174216691e69f56872663139d396b10ded319cb4bb1e"
    );
    assert_eq!(
        create_l1_action_hash_hex(&action, NONCE_SMALL, None, Some(NONCE_SMALL)).unwrap(),
        "0xc30b002ba3775e4c31c43c1dfd3291dfc85c6ae06c6b9f393991de86cad5fac7"
    );
    assert_eq!(
        create_l1_action_hash_hex(&action, NONCE_SMALL, Some(VAULT), Some(NONCE_SMALL)).unwrap(),
        "0x2d62412aa0fc57441b5189841d81554a6a9680bf07204e1454983a9ca44f0744"
    );

    // Rejects malformed vault addresses
    for bad_vault in [
        "0x12345678901234567890123456789012345678",
        &format!("0x{}", "12".repeat(32)),
        &format!("12{}", "34".repeat(20)),
        "0x123456789012345678901234567890123456789g",
    ] {
        let err = create_l1_action_hash_hex(&action, NONCE_SMALL, Some(bad_vault), None)
            .unwrap_err();
        assert!(
            err.to_string().contains("Invalid vault address"),
            "vault={bad_vault}, err={err}"
        );
    }

    let wallet = PrivateKeyWallet::from_hex(WELL_KNOWN_KEY).unwrap();
    let mainnet_sig = sign_l1_action(&wallet, &action, NONCE_SMALL, None, None, false).unwrap();
    assert_eq!(
        mainnet_sig,
        Signature {
            r: "0x61078d8ffa3cb591de045438a1ae2ed299b271891d1943a33901e7cfb3a31ed8".to_owned(),
            s: "0x0e91df4f9841641d3322dad8d932874b74d7e082cdb5b533f804964a6963aef9".to_owned(),
            v: 28,
        }
    );

    let testnet_sig = sign_l1_action(&wallet, &action, NONCE_SMALL, None, None, true).unwrap();
    assert_eq!(
        testnet_sig,
        Signature {
            r: "0x6b0283a894d87b996ad0182b86251cc80d27d61ef307449a2ed249a508ded1f7".to_owned(),
            s: "0x6f884e79f4a0a10af62db831af6f8e03b3f11d899eb49b352f836746ee9226da".to_owned(),
            v: 27,
        }
    );
}

#[tokio::test]
async fn sign_l1_action_async_matches_sync() {
    let wallet = PrivateKeyWallet::from_hex(WELL_KNOWN_KEY).unwrap();
    let action = l1_order_action();
    let sig = sign_l1_action_async(&wallet, &action, NONCE_SMALL, None, None, false)
        .await
        .unwrap();
    assert_eq!(
        sig,
        sign_l1_action(&wallet, &action, NONCE_SMALL, None, None, false).unwrap()
    );
}

// ============================================================
// 4. ORDER_ACTION, ORDER_WITH_CLOID, CachedL1Action, L1 Agent Digests
// ============================================================

#[test]
fn order_action_cloid_hashes_cached_l1_and_agent_digests() {
    let order = msgpack_order_action();
    assert_eq!(
        create_l1_action_hash_hex(&order, NONCE_TS, None, None).unwrap(),
        "0x27015072154fc147842efc672ab345311190856b5143f4b2def65830657fb15d"
    );
    assert_eq!(
        create_l1_action_hash_hex(&order, NONCE_TS, Some(VAULT), None).unwrap(),
        "0x97b7dcbe2aab13e2cbf892b763539fc8523bbca25581bde7cbeac086bd6386c9"
    );
    assert_eq!(
        create_l1_action_hash_hex(&order, NONCE_TS, None, Some(EXPIRES_TS)).unwrap(),
        "0x0c512d99d15f7ea570cb78d8394e1e5e8f7926c92365ffd1300a21de0e679204"
    );
    assert_eq!(
        create_l1_action_hash_hex(&order, NONCE_TS, Some(VAULT), Some(EXPIRES_TS)).unwrap(),
        "0xc97ab6a8dfcf13f067c465d93b93b1d925d193f5103a995116598f5431d770fe"
    );

    let cloid = order_with_cloid_action();
    assert_eq!(
        create_l1_action_hash_hex(&cloid, NONCE_TS, None, None).unwrap(),
        "0x124a730fa73e0369fa3cb2183bc6cce521491bee320b80d4b7a2062dd0f11578"
    );

    // L1 Agent Digests (fastDigest.test.ts)
    let action_hash =
        decode_hex_fixed::<32>("0x27015072154fc147842efc672ab345311190856b5143f4b2def65830657fb15d")
            .unwrap();
    assert_eq!(
        create_l1_agent_digest_hex(&action_hash, false),
        "0xcf97446596762e207bece6115520a233d4cec3c8f22c5193a633baa610233d8e"
    );
    assert_eq!(
        create_l1_agent_digest_hex(&action_hash, true),
        "0x9e83d71366d4323b7c4830d17c68f71fb730ce3b2edf19e5110c0712140c9931"
    );
    assert_eq!(
        bytes32_to_hex0x(&create_l1_agent_digest_bytes(&action_hash, false)),
        "0xcf97446596762e207bece6115520a233d4cec3c8f22c5193a633baa610233d8e"
    );

    // CachedL1Action: small (< 272B, no prefix checkpoint) & large (>= 272B, prefix checkpoint)
    let small_cached = CachedL1Action::new(&order).unwrap();
    assert!(small_cached.msgpack_bytes().len() < CHECKPOINT_MIN_BYTES);
    assert!(!small_cached.has_prefix_checkpoint());
    assert_eq!(
        small_cached.hash_hex(NONCE_TS, Some(VAULT), Some(EXPIRES_TS)).unwrap(),
        "0xc97ab6a8dfcf13f067c465d93b93b1d925d193f5103a995116598f5431d770fe"
    );

    let batch_orders: Vec<Value> = (0..100)
        .map(|i| {
            json!({
                "a": i % 200,
                "b": i % 2 == 0,
                "p": "30000",
                "s": "0.001",
                "r": false,
                "t": { "limit": { "tif": "Gtc" } }
            })
        })
        .collect();
    let large_action = json!({
        "type": "order",
        "orders": batch_orders,
        "grouping": "na"
    });
    let large_cached = CachedL1Action::new(&large_action).unwrap();
    assert!(large_cached.msgpack_bytes().len() >= CHECKPOINT_MIN_BYTES);
    assert!(large_cached.has_prefix_checkpoint());
    // Exact preimage length matches keccak.test.ts: 4443 bytes total = 4434 msgpack + 9 tail
    assert_eq!(large_cached.msgpack_bytes().len(), 4434);

    let wallet = PrivateKeyWallet::from_hex(WELL_KNOWN_KEY).unwrap();
    for &n in &[0u64, 1, 255, u32::MAX as u64, 1u64 << 32, NONCE_TS] {
        for vault in [None, Some(VAULT)] {
            for exp in [None, Some(n + 100)] {
                assert_eq!(
                    large_cached.hash_bytes(n, vault, exp).unwrap(),
                    create_l1_action_hash_bytes(&large_action, n, vault, exp).unwrap()
                );
            }
        }
    }
    assert_eq!(
        large_cached.sign(&wallet, NONCE_TS, Some(VAULT), Some(EXPIRES_TS), true).unwrap(),
        sign_l1_action(&wallet, &large_action, NONCE_TS, Some(VAULT), Some(EXPIRES_TS), true)
            .unwrap()
    );
}

// ============================================================
// 5. MultiSig Outer Digests (multiSigDigest.test.ts)
// ============================================================

#[test]
fn multi_sig_outer_digests_match_ts_vectors() {
    let hash =
        decode_hex_fixed::<32>("0x27015072154fc147842efc672ab345311190856b5143f4b2def65830657fb15d")
            .unwrap();

    assert_eq!(
        create_multi_sig_digest_hex(&hash, NONCE_TS, "0x66eee", false).unwrap(),
        "0x8787c4dec7b0239c00061e871f021ea12acf7cbc3d48cc68f9878bbd52bb4083"
    );
    assert_eq!(
        create_multi_sig_digest_hex(&hash, NONCE_TS, "0x66eee", true).unwrap(),
        "0x9b0b43aec4718137453fba362dcb1934b80de0c80744e8f616b71103736d72f3"
    );
    assert_eq!(
        create_multi_sig_digest_hex(&hash, NONCE_TS, "0x1", false).unwrap(),
        "0xe5df1546b9bc112c730d60f1f6e7c8574abd72a32ccf4bf25dd9fbe43fcb9aa5"
    );
}

// ============================================================
// 6. UserSigned (UsdSend signature, ApproveAgent digest, edge cases)
// ============================================================

const USD_SEND_SPEC: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:UsdSend",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "destination", field_type: "string" },
        Eip712Field { name: "amount", field_type: "string" },
        Eip712Field { name: "time", field_type: "uint64" },
    ],
};

const APPROVE_AGENT_SPEC: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:ApproveAgent",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "agentAddress", field_type: "address" },
        Eip712Field { name: "agentName", field_type: "string" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

const USER_SET_ABSTRACTION_SPEC: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:UserSetAbstraction",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "user", field_type: "address" },
        Eip712Field { name: "abstraction", field_type: "string" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

const SEND_TO_EVM_SPEC: Eip712TypeSpec = Eip712TypeSpec {
    primary_type: "HyperliquidTransaction:SendToEvmWithData",
    fields: &[
        Eip712Field { name: "hyperliquidChain", field_type: "string" },
        Eip712Field { name: "token", field_type: "string" },
        Eip712Field { name: "amount", field_type: "string" },
        Eip712Field { name: "sourceDex", field_type: "string" },
        Eip712Field { name: "destinationRecipient", field_type: "string" },
        Eip712Field { name: "addressEncoding", field_type: "string" },
        Eip712Field { name: "destinationChainId", field_type: "uint32" },
        Eip712Field { name: "gasLimit", field_type: "uint64" },
        Eip712Field { name: "data", field_type: "bytes" },
        Eip712Field { name: "nonce", field_type: "uint64" },
    ],
};

#[test]
fn user_signed_usd_send_and_approve_agent_match_ts_vectors() {
    let wallet = PrivateKeyWallet::from_hex(WELL_KNOWN_KEY).unwrap();

    // UsdSend signature (mod.test.ts)
    let usd_send = json!({
        "hyperliquidChain": "Mainnet",
        "signatureChainId": "0x66eee",
        "destination": VAULT,
        "amount": "1000",
        "time": NONCE_SMALL
    });
    let sig = sign_user_signed_action(&wallet, &usd_send, &USD_SEND_SPEC).unwrap();
    assert_eq!(
        sig,
        Signature {
            r: "0xf777c38efe7c24cc71209526ae608f4e384d0586edf578f0e97b4b9f7c7adcc6".to_owned(),
            s: "0x104a4a97c48ae77bf5bd777bdd45fe72d8f5ff29116b5ff64fd8cfe4ea610786".to_owned(),
            v: 28,
        }
    );

    // ApproveAgent digest (userSignedDigest.test.ts)
    let approve_agent = json!({
        "type": "approveAgent",
        "signatureChainId": "0x66eee",
        "hyperliquidChain": "Mainnet",
        "agentAddress": VAULT,
        "agentName": "Agent",
        "nonce": NONCE_TS
    });
    assert_eq!(
        create_user_signed_digest_hex(&approve_agent, &APPROVE_AGENT_SPEC, "0x66eee").unwrap(),
        "0x3df7ffbed96976200c31604dd7626e6a6da2733a6dad32681027e908d7294117"
    );

    // Valid checksummed address encodes identically to lowercase; bad checksum rejected
    let approve_checksum = json!({
        "type": "approveAgent",
        "signatureChainId": "0x66eee",
        "hyperliquidChain": "Mainnet",
        "agentAddress": wallet.address_checksum(),
        "agentName": "Agent",
        "nonce": NONCE_TS
    });
    let approve_lower = json!({
        "type": "approveAgent",
        "signatureChainId": "0x66eee",
        "hyperliquidChain": "Mainnet",
        "agentAddress": wallet.address(),
        "agentName": "Agent",
        "nonce": NONCE_TS
    });
    assert_eq!(
        create_user_signed_digest_hex(&approve_checksum, &APPROVE_AGENT_SPEC, "0x66eee").unwrap(),
        create_user_signed_digest_hex(&approve_lower, &APPROVE_AGENT_SPEC, "0x66eee").unwrap()
    );

    let approve_bad_checksum = json!({
        "type": "approveAgent",
        "signatureChainId": "0x66eee",
        "hyperliquidChain": "Mainnet",
        "agentAddress": "0x5aaeb6053F3E94C9b9A09f33669435E7Ef1BeAed",
        "agentName": "Agent",
        "nonce": NONCE_TS
    });
    assert!(
        create_user_signed_digest_hex(&approve_bad_checksum, &APPROVE_AGENT_SPEC, "0x66eee")
            .is_err()
    );

    // SendToEvmWithData exercises `bytes` (empty and non-empty) and `uint32`
    let evm_empty = json!({
        "hyperliquidChain": "Testnet",
        "token": "USDC:0xeb62eee3685fc4c43992febcd9e75443",
        "amount": "0.1",
        "sourceDex": "spot",
        "destinationRecipient": "0xabcdefabcdefabcdefabcdefabcdefabcdefabcd",
        "addressEncoding": "hex",
        "destinationChainId": 0,
        "gasLimit": 0,
        "data": "0x",
        "nonce": 0
    });
    assert!(create_user_signed_digest_hex(&evm_empty, &SEND_TO_EVM_SPEC, "0x66eee").is_ok());

    // Overflowing uint32 rejected
    let mut evm_overflow = evm_empty.clone();
    evm_overflow["destinationChainId"] = json!(u32::MAX as u64 + 1);
    assert!(create_user_signed_digest_hex(&evm_overflow, &SEND_TO_EVM_SPEC, "0x66eee").is_err());

    // Spec invariant checks
    let bad_primary = Eip712TypeSpec {
        primary_type: "EIP712Domain",
        fields: &[Eip712Field { name: "hyperliquidChain", field_type: "string" }],
    };
    assert!(matches!(
        validate_user_signed_spec(&bad_primary),
        Err(HyperliquidError::General(_))
    ));
    let bad_first_field = Eip712TypeSpec {
        primary_type: "HyperliquidTransaction:Bad",
        fields: &[Eip712Field { name: "nonce", field_type: "uint64" }],
    };
    assert!(matches!(
        validate_user_signed_spec(&bad_first_field),
        Err(HyperliquidError::General(_))
    ));
}

// ============================================================
// 7. MultiSig L1 & UserSigned Full Orchestration (mod.test.ts)
// ============================================================

#[test]
fn multi_sig_l1_and_user_signed_match_ts_vectors() {
    let wallet: Arc<dyn Wallet> = Arc::new(PrivateKeyWallet::from_hex(WELL_KNOWN_KEY).unwrap());
    let signers = vec![wallet];

    // 7a. sign_multi_sig_l1
    let l1_action = l1_order_action();
    let (wrapper, sig) = sign_multi_sig_l1(
        &signers,
        VAULT,
        &l1_action,
        NONCE_SMALL,
        None,
        None,
        "0x66eee",
        false,
    )
    .unwrap();

    // Verify exact key order on wrapper & payload
    let top_keys: Vec<&str> = wrapper
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        top_keys,
        vec!["type", "signatureChainId", "signatures", "payload"]
    );
    let payload_keys: Vec<&str> = wrapper["payload"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(payload_keys, vec!["multiSigUser", "outerSigner", "action"]);

    assert_eq!(
        wrapper,
        json!({
            "type": "multiSig",
            "signatureChainId": "0x66eee",
            "signatures": [
                {
                    "r": "0x12a4e2b7cfc2b5fc3d1e7847573de88bf1172731392be62fa6a9f2de3772b5ba",
                    "s": "0x565f4ad818ae04b26624e548ed3d2a9d5a41a8b6460cfc1555a0fe07d6a56121",
                    "v": 27
                }
            ],
            "payload": {
                "multiSigUser": VAULT,
                "outerSigner": WELL_KNOWN_ADDR,
                "action": l1_action
            }
        })
    );
    assert_eq!(
        sig,
        Signature {
            r: "0x6ce5dcb0b71db89f2b94f1427533013457e93d9b3f2b3d2b84bf8a0cb0ec008f".to_owned(),
            s: "0x04e8981a177b328bebaae28598827f0aeee8be5b6f62756d81f6e71830c2103d".to_owned(),
            v: 28,
        }
    );

    // 7b. sign_multi_sig_user_signed (UsdSend)
    let usd_send = json!({
        "hyperliquidChain": "Mainnet",
        "signatureChainId": "0x66eee",
        "destination": VAULT,
        "amount": "1000",
        "time": NONCE_SMALL
    });
    let (wrapper_usd, sig_usd) = sign_multi_sig_user_signed(
        &signers,
        VAULT,
        &usd_send,
        None,
        &USD_SEND_SPEC,
        false,
    )
    .unwrap();
    assert_eq!(
        wrapper_usd,
        json!({
            "type": "multiSig",
            "signatureChainId": "0x66eee",
            "signatures": [
                {
                    "r": "0xccc3921f376f76abb13fbc2892808acea98fa7471633c103430f407f75b64375",
                    "s": "0x5b8f3608927dddafdc6b8a9a7ee95177caa9eb3e00c81af21892cb80b2bcfb15",
                    "v": 28
                }
            ],
            "payload": {
                "multiSigUser": VAULT,
                "outerSigner": WELL_KNOWN_ADDR,
                "action": usd_send
            }
        })
    );
    assert_eq!(
        sig_usd,
        Signature {
            r: "0x8927ad27b2ee54f6c4d6fb2ae4841835dd3c82c705a0afd055c8ce75ae3f4130".to_owned(),
            s: "0x7b555ee328026846560fed75501b1af2c4774636d5e06f09fe8c9faee9ee4075".to_owned(),
            v: 27,
        }
    );

    // 7c. sign_multi_sig_user_signed (UserSetAbstraction with distinct payloadAction: "disabled" -> "i",
    //     inner trimmed 63-hex-char s = 65 chars including 0x!)
    let set_abs_action = json!({
        "type": "userSetAbstraction",
        "signatureChainId": "0x66eee",
        "hyperliquidChain": "Testnet",
        "user": "0x3b4d2cc2e144a0044002506c8b44508e9ace82e9",
        "abstraction": "disabled",
        "nonce": 1_780_130_409_592u64
    });
    let set_abs_payload = json!({
        "type": "userSetAbstraction",
        "signatureChainId": "0x66eee",
        "hyperliquidChain": "Testnet",
        "user": "0x3b4d2cc2e144a0044002506c8b44508e9ace82e9",
        "abstraction": "i",
        "nonce": 1_780_130_409_592u64
    });
    let (wrapper_abs, sig_abs) = sign_multi_sig_user_signed(
        &signers,
        VAULT,
        &set_abs_action,
        Some(&set_abs_payload),
        &USER_SET_ABSTRACTION_SPEC,
        true,
    )
    .unwrap();
    let inner_s = wrapper_abs["signatures"][0]["s"].as_str().unwrap();
    assert_eq!(inner_s.len(), 65, "expected 0x + 63 trimmed hex chars");
    assert_eq!(
        wrapper_abs,
        json!({
            "type": "multiSig",
            "signatureChainId": "0x66eee",
            "signatures": [
                {
                    "r": "0xbeaaefe1f198650d10751bde2d398f2c27b00ce27df76b02a49e01b6cf674a0c",
                    "s": "0x918a44e4ec29e6cba349ee48a177490d04e7b01ea23fd6845c274dc7150e91c",
                    "v": 27
                }
            ],
            "payload": {
                "multiSigUser": VAULT,
                "outerSigner": WELL_KNOWN_ADDR,
                "action": {
                    "type": "userSetAbstraction",
                    "signatureChainId": "0x66eee",
                    "hyperliquidChain": "Testnet",
                    "user": "0x3b4d2cc2e144a0044002506c8b44508e9ace82e9",
                    "abstraction": "i",
                    "nonce": 1_780_130_409_592u64
                }
            }
        })
    );
    assert_eq!(
        sig_abs,
        Signature {
            r: "0x28159b1dc1496ca8d81c2aee9f2f73882b6f6f7f6a54509010cbdb08c5302699".to_owned(),
            s: "0x0d6832d115cd3149302afcbe1189875bc46e12f025d59aa618676f29cdc4ce6f".to_owned(),
            v: 28,
        }
    );
    // Original action must stay untouched
    assert_eq!(set_abs_action["abstraction"], "disabled");
}

// ============================================================
// 8. Wide-Integer Msgpack Byte Vectors & 6 Pinned Actions
//    (msgpackWideInt.test.ts)
// ============================================================

#[test]
fn msgpack_wide_integers_and_edge_cases_match_byte_vectors() {
    let literals: &[(Value, &str)] = &[
        (json!(1u64 << 32), "cf0000000100000000"),
        (json!((1u64 << 33) - 1), "cf00000001ffffffff"),
        (json!(41_234_567_890u64), "cf0000000999c592d2"),
        (json!((1u64 << 53) - 1), "cf001fffffffffffff"),
        (json!(-(1i64 << 31) - 1), "d3ffffffff7fffffff"),
        (json!(-(1i64 << 32)), "d3ffffffff00000000"),
        (json!(-(1i64 << 32) - 1), "d3fffffffeffffffff"),
        (json!(-((1i64 << 53) - 1)), "d3ffe0000000000001"),
    ];
    for (val, expected_hex) in literals {
        let bytes = encode_l1_to_vec(val).unwrap();
        let actual_hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(actual_hex, *expected_hex, "val={val}");
    }

    // Width boundaries: uint32 max, int32 min, -0.0, 1e300, UTF-8 byte-length headers
    assert_eq!(encode_l1_to_vec(&json!(u32::MAX)).unwrap()[0], 0xce);
    assert_eq!(encode_l1_to_vec(&json!(i32::MIN)).unwrap()[0], 0xd2);
    assert_eq!(encode_l1_to_vec(&json!(-32)).unwrap(), vec![0xe0]);
    assert_eq!(encode_l1_to_vec(&json!(-33)).unwrap(), vec![0xd0, 0xdf]);
    assert_eq!(encode_l1_to_vec(&json!(-0.0_f64)).unwrap(), vec![0x00]);
    assert_eq!(encode_l1_to_vec(&json!(1e300_f64)).unwrap()[0], 0xcb);
    assert_eq!(encode_l1_to_vec(&json!(2.0_f64.powi(53))).unwrap()[0], 0xcb);
    assert_eq!(encode_l1_to_vec(&json!(-2.0_f64.powi(53))).unwrap()[0], 0xcb);

    // Non-ASCII string uses UTF-8 byte length: 16 * "é" (2 bytes each) = 32 bytes -> str8 (0xd9, 32)
    let sixteen_e_acute = "\u{00e9}".repeat(16);
    let encoded_str = encode_l1_to_vec(&json!(sixteen_e_acute)).unwrap();
    assert_eq!(encoded_str[0], 0xd9);
    assert_eq!(encoded_str[1], 32);
    assert_eq!(encoded_str.len(), 34);

    // Writer reuse & raw helpers
    let mut w = MsgpackWriter::with_capacity(64);
    w.write_u8(0x01);
    w.write_u64_be(0x0102_0304_0506_0708);
    w.write_raw(&[0xaa, 0xbb]);
    assert_eq!(
        w.as_bytes(),
        &[0x01, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0xaa, 0xbb]
    );
    w.clear();
    assert!(w.is_empty());
}

#[test]
fn wide_int_pinned_actions_hashes_and_signatures_match_ts() {
    let wallet = PrivateKeyWallet::from_hex(WELL_KNOWN_KEY).unwrap();
    let order = json!({
        "a": 0,
        "b": true,
        "p": "30000",
        "s": "0.1",
        "r": false,
        "t": { "limit": { "tif": "Gtc" } }
    });

    struct Fixture {
        name: &'static str,
        action: Value,
        hash: &'static str,
        hash_vault_expiry: &'static str,
        mainnet: (&'static str, &'static str, u8),
        testnet: (&'static str, &'static str, u8),
    }

    let fixtures = vec![
        Fixture {
            name: "cancel with wide order IDs",
            action: json!({
                "type": "cancel",
                "cancels": [
                    { "a": 0, "o": 41_234_567_890u64 },
                    { "a": 7, "o": 4_294_967_296u64 },
                    { "a": 110_000, "o": (1u64 << 53) - 1 }
                ]
            }),
            hash: "0x0953e0731ae787390ee7c04f1b984f462b3e2639f10230da2a7822dbd236a0e5",
            hash_vault_expiry: "0xf60a2680a480205f3d16646381d2986f7cac57c514e91445f9a8e8ec63c07693",
            mainnet: (
                "0xf69451e5f02794784f4f471b1e8af7ac05527daf32df56c63d04f7f0d691bd09",
                "0x321e78607fb966f0a0711cb072beb0e77687c6a72826138fab656c5c7ddc2ccd",
                28,
            ),
            testnet: (
                "0xed6df098c2cd4b11cfe4ccba9a66c7e36060d8a59d6f7bb68f1cd38fe37a65c5",
                "0x3915170d2cef0c6846478d8cf165eaef72ebf6eb5f7eb12c1dd4e4c726c18c5f",
                27,
            ),
        },
        Fixture {
            name: "batchModify with wide and uint32-max order IDs",
            action: json!({
                "type": "batchModify",
                "modifies": [
                    { "oid": 41_234_567_890u64, "order": order.clone() },
                    { "oid": 4_294_967_295u64, "order": order.clone() }
                ]
            }),
            hash: "0x5f0a455f9441b7005c42e6e64fc33ee215243a025766f9dc05f75766b9a47d6b",
            hash_vault_expiry: "0xf49e09008d073a2c25a269defd7665e94ed099622d14b00d2524181094a9d5e6",
            mainnet: (
                "0xa5c49b6da207b73166edb261b41b2daada265624c8614e713d602313d4ab5122",
                "0x703a49d4f0883e1c071c1ea01af357ac3c343ee41289b10cc67e12db7cd2c1f2",
                27,
            ),
            testnet: (
                "0x913dd93befe2767c6fc87e99f8b3e0d27fc3254672775f582d434c3bfec76236",
                "0x6c4fb8c82c41e22d9ffdc5c2673a83c6eb0fee837541a9507f0df61c8b373fbd",
                27,
            ),
        },
        Fixture {
            name: "modify with a wide order ID",
            action: json!({
                "type": "modify",
                "oid": 98_765_432_109u64,
                "order": order
            }),
            hash: "0x35d18a1476b5d6c44efa8a9f3e8c12582f2f59bade0c1e00b6889a4442aa404c",
            hash_vault_expiry: "0x7dae78bf7bad383a14cbc9a8765b2940e97ec29036dfb2ebaad70b5aad0c0107",
            mainnet: (
                "0x443db2e91799326fc8f138476b80ad1394f2b3a2091425752878eccd797f32f9",
                "0x6b403909deada3a617ccf537ec5f609155efe3de2d4319161fca8a5bfd414412",
                27,
            ),
            testnet: (
                "0x993d05a9f5f15c68c8822625e40030b47325fb9ee4fc57e24c1519b80619a0aa",
                "0x7c2121f03a14fc7963f2089bcd682c46ff9eadecd78a88b791999b4db3e141e9",
                27,
            ),
        },
        Fixture {
            name: "scheduleCancel with a millisecond timestamp",
            action: json!({ "type": "scheduleCancel", "time": 1_700_000_060_000u64 }),
            hash: "0x543d84c42876132614aca907b0dbd95399b942229d79e0f1c5eb81f1592e2ddf",
            hash_vault_expiry: "0x05e127a7058362a50c0866b034a604a6fb38b71aadc61245cf8da7d0896efabb",
            mainnet: (
                "0x25bb05400e3b2fa0d30366e3a69cdc27de651c0e5f1a1bd5c7762458966a6a4f",
                "0x30e4d29da35a7f390e6cae8f5184195fd64be65b3afa9bf021d24a9f44c03da6",
                27,
            ),
            testnet: (
                "0x27952106ab6947f5b04f6a0959bb2ecb623316f582b4c30184b8283fb5451a1e",
                "0x14b72883a747a0342b1b38eba9fa6f1de7636e3e7b580dcfbc2982613fd6fd5f",
                27,
            ),
        },
        Fixture {
            name: "twapCancel with a wide TWAP ID",
            action: json!({ "type": "twapCancel", "a": 3, "t": 8_589_934_593u64 }),
            hash: "0x1539cbbb6a7e4a69f15c170a3ce7b7d46cf69e804e6ace414b0767f80d4122dd",
            hash_vault_expiry: "0xa82def8df7e0a9faac60fb1a0bc58e61c1e1a6b671b274f8be40b53d520482a9",
            mainnet: (
                "0x9e79fa871866f213f80c94c5082b48643b425226098b716ba8701e1fb4156838",
                "0x728ecd3febb2e97c3d46359849576995d3684c17599c4598128c742db62af233",
                28,
            ),
            testnet: (
                "0x92ca20950864714e28682eae2dd024f6dfbebaed4d5feb0c66010afbb0e3be08",
                "0x06f09818d2885a52027297f71480e5e1b23eba4af37274e2b432462e6c22dc05",
                28,
            ),
        },
        Fixture {
            name: "negative wide integers",
            action: json!({
                "type": "cancel",
                "cancels": [
                    { "a": 0, "o": -2_147_483_649i64 },
                    { "a": 1, "o": -4_294_967_296i64 },
                    { "a": 2, "o": -((1i64 << 53) - 1) }
                ]
            }),
            hash: "0x977c82d2c2553cb2a2e7056c296584a3d642ac2a21c6fffdb74654a42f2dee3a",
            hash_vault_expiry: "0xdf3befe107bbc990a5e744192d0f0f8b7546b7d41ab13deb03d538cf00102efc",
            mainnet: (
                "0xdcbbfb8263c0fe3804340003082dca1177d100626b2011dc87c9c12ae76f6904",
                "0x5aff05c5630e2ddba3c0e442989eff485db6e519161038daa2417529fe0beb70",
                27,
            ),
            testnet: (
                "0xb693cec4d6c9aaf229b347e75943b5ba2e5b0ee615e57384cdcec4acc484ac26",
                "0x4d69c1c1aa1459207f94f15e14b78844b74542a5b2d572f3ed7f0b89374373ef",
                28,
            ),
        },
    ];

    for f in fixtures {
        assert_eq!(
            create_l1_action_hash_hex(&f.action, NONCE_TS, None, None).unwrap(),
            f.hash,
            "{}: base hash",
            f.name
        );
        assert_eq!(
            create_l1_action_hash_hex(&f.action, NONCE_TS, Some(VAULT), Some(EXPIRES_TS)).unwrap(),
            f.hash_vault_expiry,
            "{}: vault+expiry hash",
            f.name
        );
        assert_eq!(
            sign_l1_action(&wallet, &f.action, NONCE_TS, None, None, false).unwrap(),
            Signature {
                r: f.mainnet.0.to_owned(),
                s: f.mainnet.1.to_owned(),
                v: f.mainnet.2,
            },
            "{}: mainnet sig",
            f.name
        );
        assert_eq!(
            sign_l1_action(&wallet, &f.action, NONCE_TS, None, None, true).unwrap(),
            Signature {
                r: f.testnet.0.to_owned(),
                s: f.testnet.1.to_owned(),
                v: f.testnet.2,
            },
            "{}: testnet sig",
            f.name
        );
    }
}

// ============================================================
// 9. NonceManager & Timestamp Window Assertions
// ============================================================

fn wallet_key(i: usize) -> String {
    format!("0x{i:040x}")
}

#[test]
fn nonce_manager_monotonicity_and_bounded_stale_pruning() {
    let clock = Arc::new(FakeRuntime::new(1_700_000_000_000));
    let manager = NonceManager::with_config(100, clock.clone());

    let key_count = 500;
    let mut last = vec![0u64; key_count];

    // Fill 5x over capacity against frozen clock: exactly 1 scan, 0 deletions
    for (i, slot) in last.iter_mut().enumerate() {
        let n = manager.get_nonce(&wallet_key(i));
        assert_eq!(n, 1_700_000_000_000);
        *slot = n;
    }
    assert_eq!(manager.prune_scans(), 1);
    assert_eq!(manager.prune_deletes(), 0);

    // Burst 2000 calls ahead of frozen clock: nonces strictly increase, no extra scans!
    for step in 0..2_000 {
        let i = step % key_count;
        let n = manager.get_nonce(&wallet_key(i));
        assert!(n > last[i], "nonce regressed for key {i}: {} -> {n}", last[i]);
        assert!(n > 1_700_000_000_000);
        last[i] = n;
    }
    assert_eq!(manager.prune_scans(), 1);
    assert_eq!(manager.prune_deletes(), 0);

    // Advance past PRUNE_INTERVAL_MS: next call triggers 1 rescan reclaiming all 500 stale entries
    let pre_eviction = manager.get_nonce(&wallet_key(0));
    clock.advance_ms(PRUNE_INTERVAL_MS as f64);
    let post_eviction = manager.get_nonce(&wallet_key(0));
    assert_eq!(manager.prune_scans(), 2);
    assert_eq!(manager.prune_deletes(), key_count as u64);
    assert_eq!(post_eviction, 1_700_000_001_000);
    assert!(post_eviction > pre_eviction);
    assert_eq!(manager.len(), 1);

    // Backwards clock step re-arms prune immediately without evicting live entries
    let clock2 = Arc::new(FakeRuntime::new(1_700_000_000_000));
    let mgr2 = NonceManager::with_config(100, clock2.clone());
    for i in 0..key_count {
        mgr2.get_nonce(&wallet_key(i));
    }
    assert_eq!(mgr2.prune_scans(), 1);
    clock2.set_wall_ms(1_700_000_000_000 - 3_600_000);
    let after_step = mgr2.get_nonce(&wallet_key(0));
    assert_eq!(mgr2.prune_scans(), 2);
    assert_eq!(mgr2.prune_deletes(), 0);
    assert!(after_step > 1_700_000_000_000);

    // Global singleton works and stays monotonic
    let g1 = NonceManager::global().get_nonce("parity-test-global:false");
    let g2 = NonceManager::global().get_nonce("parity-test-global:false");
    assert!(g2 > g1);
}

#[test]
fn nonce_and_expires_after_window_assertions() {
    let now: i64 = 1_700_000_000_000;

    // Nonce valid strictly inside (now - 2 days, now + 1 day)
    assert!(assert_nonce_window(now as u64, now).is_ok());
    assert!(assert_nonce_window((now - NONCE_MAX_AGE_MS + 1) as u64, now).is_ok());
    assert!(assert_nonce_window((now + NONCE_MAX_LEAD_MS - 1) as u64, now).is_ok());

    // Boundary & out-of-window nonces rejected
    assert!(assert_nonce_window((now - NONCE_MAX_AGE_MS) as u64, now).is_err());
    assert!(assert_nonce_window((now + NONCE_MAX_LEAD_MS) as u64, now).is_err());
    assert!(assert_nonce_window(1_700_000_000, now).is_err()); // seconds scale (< 1e12)

    // expiresAfter valid strictly inside (now, now + 1 day)
    assert!(assert_expires_after_window((now + 1) as u64, now).is_ok());
    assert!(assert_expires_after_window((now + NONCE_MAX_LEAD_MS - 1) as u64, now).is_ok());

    // Boundary, expired, and seconds-scale expiresAfter rejected
    assert!(assert_expires_after_window(now as u64, now).is_err());
    assert!(assert_expires_after_window((now - 1) as u64, now).is_err());
    assert!(assert_expires_after_window((now + NONCE_MAX_LEAD_MS) as u64, now).is_err());
    assert!(assert_expires_after_window(1_700_000_000, now).is_err());
}
