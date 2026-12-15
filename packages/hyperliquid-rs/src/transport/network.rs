//! Match a transport's `is_testnet` flag to the Hyperliquid host it dials, and centralize
//! official Hyperliquid HTTP/WS URL constants.
//!
//! Mirrors `packages/hyperliquid/src/transport/_network.ts`.

use crate::errors::{HyperliquidError, Result};
use url::Url;

/// Official mainnet HTTP API URL (`info` and `exchange`).
pub const MAINNET_API_URL: &str = "https://api.hyperliquid.xyz";
/// Official testnet HTTP API URL (`info` and `exchange`).
pub const TESTNET_API_URL: &str = "https://api.hyperliquid-testnet.xyz";
/// Official mainnet HTTP RPC URL (`explorer`).
pub const MAINNET_RPC_URL: &str = "https://rpc.hyperliquid.xyz";
/// Official testnet HTTP RPC URL (`explorer`).
pub const TESTNET_RPC_URL: &str = "https://rpc.hyperliquid-testnet.xyz";

/// Official mainnet WebSocket API URL.
pub const MAINNET_API_WS_URL: &str = "wss://api.hyperliquid.xyz/ws";
/// Official testnet WebSocket API URL.
pub const TESTNET_API_WS_URL: &str = "wss://api.hyperliquid-testnet.xyz/ws";
/// Official mainnet WebSocket RPC URL.
pub const MAINNET_RPC_WS_URL: &str = "wss://rpc.hyperliquid.xyz/ws";
/// Official testnet WebSocket RPC URL.
pub const TESTNET_RPC_WS_URL: &str = "wss://rpc.hyperliquid-testnet.xyz/ws";

/// Returns whether `url` targets an official Hyperliquid host.
///
/// Returns `Some(true)` for official testnet hosts (`api.hyperliquid-testnet.xyz`,
/// `rpc.hyperliquid-testnet.xyz`), `Some(false)` for official mainnet hosts
/// (`api.hyperliquid.xyz`, `rpc.hyperliquid.xyz`), and `None` for any custom host or
/// non-URL string. Path, query, port, userinfo, and a single trailing dot on the hostname
/// are ignored.
pub fn known_hyperliquid_is_testnet(url: &str) -> Option<bool> {
    let parsed = Url::parse(url).ok()?;
    let raw_host = parsed.host_str()?;
    let host = raw_host.strip_suffix('.').unwrap_or(raw_host);
    match host {
        "api.hyperliquid-testnet.xyz" | "rpc.hyperliquid-testnet.xyz" => Some(true),
        "api.hyperliquid.xyz" | "rpc.hyperliquid.xyz" => Some(false),
        _ => None,
    }
}

/// Resolves `is_testnet` from an optional explicit flag and any known Hyperliquid URLs.
///
/// - When `explicit` is `None`, derives the network from any known official host in `urls`,
///   defaulting to `false` (mainnet) if every URL is `None` or a custom host.
/// - Returns `Err(HyperliquidError::Validation)` if two known hosts disagree (one mainnet,
///   one testnet), or if `explicit` disagrees with a known host.
/// - Custom hosts (proxies, local nodes, private relays) are never rejected.
pub fn resolve_transport_is_testnet(
    label: &str,
    explicit: Option<bool>,
    urls: &[Option<&str>],
) -> Result<bool> {
    let mut derived: Option<bool> = None;
    let mut derived_from: Option<&str> = None;

    for url_opt in urls {
        let Some(url) = *url_opt else {
            continue;
        };
        let Some(network) = known_hyperliquid_is_testnet(url) else {
            continue;
        };
        if let Some(prev) = derived {
            if prev != network {
                let prev_url = derived_from.unwrap_or("url");
                return Err(HyperliquidError::validation(format!(
                    "{label}: {prev_url} is Hyperliquid {} but {url} is Hyperliquid {}. \
                     Use one network, or omit is_testnet to derive it. Custom hosts are not checked.",
                    network_name(prev),
                    network_name(network),
                )));
            }
        }
        derived = Some(network);
        derived_from = Some(url);
    }

    match explicit {
        None => Ok(derived.unwrap_or(false)),
        Some(exp) => {
            if let Some(d) = derived {
                if d != exp {
                    let source = derived_from.unwrap_or("url");
                    return Err(HyperliquidError::validation(format!(
                        "{label}: is_testnet is {exp} but {source} is Hyperliquid {}. \
                         Set is_testnet to match that host, or omit it to derive the network. \
                         Custom hosts are not checked.",
                        network_name(d),
                    )));
                }
            }
            Ok(exp)
        }
    }
}

#[inline]
const fn network_name(is_testnet: bool) -> &'static str {
    if is_testnet {
        "testnet"
    } else {
        "mainnet"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_official_hosts_and_ignores_path_query_case_trailing_dot() {
        assert_eq!(known_hyperliquid_is_testnet(MAINNET_API_URL), Some(false));
        assert_eq!(known_hyperliquid_is_testnet(MAINNET_RPC_URL), Some(false));
        assert_eq!(known_hyperliquid_is_testnet(MAINNET_API_WS_URL), Some(false));
        assert_eq!(known_hyperliquid_is_testnet(MAINNET_RPC_WS_URL), Some(false));

        assert_eq!(known_hyperliquid_is_testnet(TESTNET_API_URL), Some(true));
        assert_eq!(known_hyperliquid_is_testnet(TESTNET_RPC_URL), Some(true));
        assert_eq!(known_hyperliquid_is_testnet(TESTNET_API_WS_URL), Some(true));
        assert_eq!(known_hyperliquid_is_testnet(TESTNET_RPC_WS_URL), Some(true));

        assert_eq!(
            known_hyperliquid_is_testnet("https://API.HYPERLIQUID-TESTNET.XYZ.:8443/info?foo=bar"),
            Some(true)
        );
        assert_eq!(
            known_hyperliquid_is_testnet("https://user:pass@api.hyperliquid.xyz./exchange"),
            Some(false)
        );
        // Double trailing dot is not stripped
        assert_eq!(
            known_hyperliquid_is_testnet("https://api.hyperliquid.xyz../info"),
            None
        );
        // Custom hosts and invalid URLs yield None
        assert_eq!(
            known_hyperliquid_is_testnet("https://proxy.example.com/api.hyperliquid.xyz"),
            None
        );
        assert_eq!(known_hyperliquid_is_testnet("http://127.0.0.1:8080"), None);
        assert_eq!(known_hyperliquid_is_testnet("not a url"), None);
    }

    #[test]
    fn resolves_network_and_rejects_mismatches() {
        assert!(!resolve_transport_is_testnet("HttpTransport", None, &[None, None]).unwrap());
        assert!(
            resolve_transport_is_testnet("HttpTransport", None, &[Some(TESTNET_API_URL), None])
                .unwrap()
        );
        assert!(
            !resolve_transport_is_testnet(
                "HttpTransport",
                None,
                &[Some("https://custom.local"), Some(MAINNET_RPC_URL)]
            )
            .unwrap()
        );
        assert!(
            resolve_transport_is_testnet(
                "HttpTransport",
                Some(true),
                &[Some("https://custom.local")]
            )
            .unwrap()
        );

        // Explicit flag disagrees with known host
        let err = resolve_transport_is_testnet(
            "HttpTransport",
            Some(false),
            &[Some(TESTNET_API_URL)],
        )
        .unwrap_err();
        assert!(matches!(err, HyperliquidError::Validation(_)));

        // Conflicting mainnet and testnet URLs
        let err = resolve_transport_is_testnet(
            "HttpTransport",
            None,
            &[Some(MAINNET_API_URL), Some(TESTNET_RPC_URL)],
        )
        .unwrap_err();
        assert!(matches!(err, HyperliquidError::Validation(_)));
    }
}
