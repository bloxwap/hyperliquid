//! Signing, Keccak-256, L1 Msgpack, EIP-712, Multi-Sig, Wallet & Nonce management.

pub mod keccak;
pub mod l1;
pub mod msgpack;
pub mod multi_sig;
pub mod nonce;
pub mod user_signed;
pub mod wallet;

pub use keccak::{
    keccak256, KeccakPrefix, AGENT_TYPEHASH, DOMAIN_VERSION_HASH, EIP712_DOMAIN_TYPEHASH,
    HYPERLIQUID_CHAIN_HASH_MAINNET, HYPERLIQUID_CHAIN_HASH_TESTNET, KECCAK256_EMPTY,
    L1_DOMAIN_SEPARATOR, MULTI_SIG_DOMAIN_NAME_HASH, SEND_MULTI_SIG_TYPEHASH, SOURCE_HASH_MAINNET,
    SOURCE_HASH_TESTNET,
};
pub use l1::{
    create_l1_action_hash_bytes, create_l1_action_hash_from_msgpack, create_l1_action_hash_hex,
    create_l1_agent_digest_bytes, create_l1_agent_digest_hex, sign_l1_action, sign_l1_action_async,
    sign_l1_action_hash, CachedL1Action, CHECKPOINT_MIN_BYTES,
};
pub use msgpack::{encode_l1_to_vec, encode_multi_sig_inner, MsgpackWriter};
pub use multi_sig::{
    create_multi_sig_digest_bytes, create_multi_sig_digest_hex, sign_multi_sig_l1,
    sign_multi_sig_user_signed,
};
pub use nonce::{
    assert_expires_after_window, assert_nonce_window, NonceManager, DEFAULT_MAX_ENTRIES,
    MILLISECOND_TIMESTAMP_FLOOR, NONCE_MAX_AGE_MS, NONCE_MAX_LEAD_MS, PRUNE_INTERVAL_MS,
};
pub use user_signed::{
    create_user_signed_digest_bytes, create_user_signed_digest_hex,
    hyperliquid_sign_domain_separator, sign_user_signed_action, sign_user_signed_action_async,
    validate_user_signed_spec, Eip712Field, Eip712TypeSpec,
};
pub use wallet::{
    is_valid_eip55_checksum, to_eip55_checksum, verify_secp256k1_kat, warmup_signing, AsyncWallet,
    PrivateKeyWallet, Wallet,
};
