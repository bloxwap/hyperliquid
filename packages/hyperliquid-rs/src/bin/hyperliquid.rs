//! Native Rust CLI and local HTTP/WebSocket RPC proxy/echo binary for Hyperliquid (`bloxwap-hyperliquid`).

#![forbid(unsafe_code)]

use clap::{Args, Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use hyperliquid::api::info::{
    AllMidsParams as InfoAllMidsParams, ClearinghouseStateParams, L2BookParams as InfoL2BookParams,
    MetaAndAssetCtxsParams, MetaParams, OpenOrdersParams, UserFillsParams,
};
use hyperliquid::api::subscription::{
    AllMidsParams as SubAllMidsParams, BboParams, L2BookParams as SubL2BookParams, TradesParams,
};
use hyperliquid::signing::{
    create_l1_action_hash_bytes, create_l1_agent_digest_hex, sign_l1_action_hash,
    verify_secp256k1_kat, PrivateKeyWallet, Wallet,
};
use hyperliquid::transport::ReconnectOptions;
use hyperliquid::{
    bytes32_to_hex0x, cloid_from_int, float_to_wire, format_price, format_size, Endpoint,
    ExplorerClient, HttpTransport, HttpTransportOptions, HyperliquidError, InfoClient, MarketType,
    RequestTransport, Result, SubscribeOptions, Subscription, SubscriptionClient,
    WebSocketTransport, WebSocketTransportOptions, MAINNET_API_URL, MAINNET_API_WS_URL,
    MAINNET_RPC_URL, TESTNET_API_URL, TESTNET_API_WS_URL, TESTNET_RPC_URL,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::future::Future;
use std::io::{self, Read as _, Write as _};
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use std::net::SocketAddr;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Semaphore};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_RPC_CONNECTIONS: usize = 256;
const MAX_WS_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_WS_FRAME_BYTES: usize = 1024 * 1024;
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(10);
const WS_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// Native Rust Hyperliquid SDK CLI & local HTTP/WS RPC proxy.
#[derive(Debug, Parser)]
#[command(
    name = "hyperliquid",
    version,
    about = "Native Rust CLI & local HTTP/WS RPC proxy for the Hyperliquid SDK (bloxwap-hyperliquid)",
    propagate_version = true
)]
struct Cli {
    #[command(flatten)]
    global: GlobalArgs,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Args)]
struct GlobalArgs {
    /// Target Hyperliquid testnet instead of mainnet.
    #[arg(long, global = true, default_value_t = false)]
    testnet: bool,

    /// Custom HTTP API base URL for /info and /exchange endpoints.
    #[arg(long, global = true, value_name = "URL")]
    api_url: Option<String>,

    /// Custom HTTP Explorer RPC base URL for /explorer endpoints.
    #[arg(long, global = true, value_name = "URL")]
    rpc_url: Option<String>,

    /// Custom WebSocket endpoint URL.
    #[arg(long, global = true, value_name = "URL")]
    ws_url: Option<String>,

    /// Request & handshake timeout in milliseconds (0 disables timeout).
    #[arg(long, global = true, value_name = "MS", default_value_t = 10_000)]
    timeout_ms: u64,

    /// Pretty-print JSON output.
    #[arg(long, global = true, default_value_t = false)]
    pretty: bool,
}

impl GlobalArgs {
    fn timeout_opt(&self) -> Option<u64> {
        (self.timeout_ms > 0).then_some(self.timeout_ms)
    }

    fn explicit_testnet(&self) -> Option<bool> {
        self.testnet.then_some(true)
    }

    fn build_http_transport(&self) -> Result<Arc<HttpTransport>> {
        let transport = HttpTransport::new(HttpTransportOptions {
            is_testnet: self.explicit_testnet(),
            api_url: self.api_url.clone(),
            rpc_url: self.rpc_url.clone(),
            timeout_ms: self.timeout_opt(),
            ..Default::default()
        })?;
        Ok(Arc::new(transport))
    }

    fn build_ws_transport(&self) -> Result<Arc<WebSocketTransport>> {
        let mut reconnect = ReconnectOptions::default();
        if let Some(ms) = self.timeout_opt() {
            reconnect.connection_timeout_ms = ms;
        }
        let transport = WebSocketTransport::new(WebSocketTransportOptions {
            is_testnet: self.explicit_testnet(),
            url: self.ws_url.clone(),
            timeout_ms: self.timeout_opt(),
            reconnect,
            ..Default::default()
        })?;
        Ok(Arc::new(transport))
    }

    fn resolved_ws_url(&self, is_testnet: bool) -> String {
        self.ws_url.clone().unwrap_or_else(|| {
            if is_testnet {
                TESTNET_API_WS_URL.to_owned()
            } else {
                MAINNET_API_WS_URL.to_owned()
            }
        })
    }
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Query Hyperliquid Info API endpoints (/info).
    Info {
        #[command(subcommand)]
        command: InfoCommand,
    },
    /// Query Hyperliquid Explorer RPC endpoints (/explorer).
    Explorer {
        #[command(subcommand)]
        command: ExplorerCommand,
    },
    /// Stream real-time Hyperliquid WebSocket subscriptions as JSON lines.
    Subscribe {
        #[command(subcommand)]
        command: SubscribeCommand,
    },
    /// Cryptographic L1 hashing, signing (via PRIVATE_KEY env var), address derivation, and KAT self-check.
    Sign {
        #[command(subcommand)]
        command: SignCommand,
    },
    /// Hyperliquid price/size formatting, float-to-wire conversion, and CLOID utilities.
    Utils {
        #[command(subcommand)]
        command: UtilsCommand,
    },
    /// Run a local HTTP (/info, /explorer, /health) and WebSocket (/ws) RPC proxy or echo server.
    #[command(alias = "serve")]
    Rpc(RpcArgs),
    /// Print bloxwap-hyperliquid version and Rust SDK parity summary.
    Version,
}

#[derive(Debug, Subcommand)]
enum InfoCommand {
    /// Fetch mid prices for all coins.
    AllMids {
        /// Optional builder-deployed perpetual DEX name.
        #[arg(long)]
        dex: Option<String>,
    },
    /// Fetch L2 order book snapshot for a coin.
    L2Book {
        /// Coin symbol (e.g., BTC, ETH).
        coin: String,
        /// Significant figures aggregation (2, 3, 4, or 5).
        #[arg(long)]
        n_sig_figs: Option<u8>,
        /// Mantissa aggregation (2 or 5; valid with --n-sig-figs 5).
        #[arg(long)]
        mantissa: Option<u8>,
    },
    /// Fetch perpetuals trading metadata (universe and margin tables).
    Meta {
        /// Optional builder-deployed perpetual DEX name.
        #[arg(long)]
        dex: Option<String>,
    },
    /// Fetch perpetuals metadata together with live asset contexts.
    MetaAndAssetCtxs {
        /// Optional builder-deployed perpetual DEX name.
        #[arg(long)]
        dex: Option<String>,
    },
    /// Fetch spot trading metadata (pairs and tokens).
    SpotMeta,
    /// Fetch perpetuals clearinghouse state for a user address.
    ClearinghouseState {
        /// 0x-prefixed 42-character user address.
        user: String,
        /// Optional builder-deployed perpetual DEX name.
        #[arg(long)]
        dex: Option<String>,
    },
    /// Fetch open orders for a user address.
    OpenOrders {
        /// 0x-prefixed 42-character user address.
        user: String,
        /// Optional builder-deployed perpetual DEX name.
        #[arg(long)]
        dex: Option<String>,
    },
    /// Fetch recent fills for a user address.
    UserFills {
        /// 0x-prefixed 42-character user address.
        user: String,
        /// Aggregate partial fills from a single crossing order.
        #[arg(long, default_value_t = false)]
        aggregate_by_time: bool,
    },
    /// Fetch exchange system status information.
    ExchangeStatus,
    /// Dispatch an arbitrary JSON payload directly to POST /info (pass '-' to read from stdin).
    Raw {
        /// JSON request payload string, or '-' to read JSON from stdin.
        json_payload: String,
    },
}

#[derive(Debug, Subcommand)]
enum ExplorerCommand {
    /// Fetch block details by block height.
    BlockDetails {
        /// Block height.
        height: u64,
    },
    /// Fetch transaction details by 66-character 0x-prefixed transaction hash.
    TxDetails {
        /// 0x-prefixed transaction hash.
        hash: String,
    },
    /// Fetch explorer transaction details for a 42-character 0x-prefixed user address.
    UserDetails {
        /// 0x-prefixed user address.
        user: String,
    },
}

#[derive(Debug, Subcommand)]
enum SubscribeCommand {
    /// Stream mid prices for all actively traded assets (allMids).
    AllMids {
        /// Optional perpetual DEX name.
        #[arg(long)]
        dex: Option<String>,
        /// Stop cleanly after receiving N events.
        #[arg(long)]
        max_events: Option<u64>,
    },
    /// Stream L2 order book snapshots for a coin (l2Book).
    L2Book {
        /// Coin symbol (e.g., BTC, ETH).
        coin: String,
        /// Significant figures aggregation (2, 3, 4, or 5).
        #[arg(long)]
        n_sig_figs: Option<u8>,
        /// Mantissa aggregation (2 or 5).
        #[arg(long)]
        mantissa: Option<u8>,
        /// Enable fast-mode L2 snapshots.
        #[arg(long, default_value_t = false)]
        fast: bool,
        /// Stop cleanly after receiving N events.
        #[arg(long)]
        max_events: Option<u64>,
    },
    /// Stream real-time trades for a coin (trades).
    Trades {
        /// Coin symbol (e.g., BTC, ETH).
        coin: String,
        /// Stop cleanly after receiving N events.
        #[arg(long)]
        max_events: Option<u64>,
    },
    /// Stream best bid and offer updates for a coin (bbo).
    Bbo {
        /// Coin symbol (e.g., BTC, ETH).
        coin: String,
        /// Stop cleanly after receiving N events.
        #[arg(long)]
        max_events: Option<u64>,
    },
    /// Stream decompressed mark and mid price updates for all assets (fastAssetCtxs).
    FastAssetCtxs {
        /// Stop cleanly after receiving N events.
        #[arg(long)]
        max_events: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
enum SignCommand {
    /// Compute the L1 action msgpack+keccak hash and EIP-712 Agent digest for an action JSON.
    L1Hash {
        /// L1 action JSON payload (preserves exact key order; pass '-' to read from stdin).
        action_json: String,
        /// Action nonce (typically current Unix timestamp in milliseconds).
        #[arg(long)]
        nonce: u64,
        /// Optional 0x-prefixed 20-byte vault or sub-account address.
        #[arg(long, value_name = "ADDR")]
        vault: Option<String>,
        /// Optional action expiry timestamp in milliseconds.
        #[arg(long)]
        expires_after: Option<u64>,
    },
    /// Sign an L1 action using the PRIVATE_KEY environment variable (never accepts key via CLI args).
    L1Sign {
        /// L1 action JSON payload (preserves exact key order; pass '-' to read from stdin).
        action_json: String,
        /// Action nonce (typically current Unix timestamp in milliseconds).
        #[arg(long)]
        nonce: u64,
        /// Optional 0x-prefixed 20-byte vault or sub-account address.
        #[arg(long, value_name = "ADDR")]
        vault: Option<String>,
        /// Optional action expiry timestamp in milliseconds.
        #[arg(long)]
        expires_after: Option<u64>,
    },
    /// Derive lowercase and EIP-55 checksummed Ethereum address from PRIVATE_KEY env var.
    Address,
    /// Run the secp256k1 known-answer test (KAT) self-check.
    Kat,
}

#[derive(Debug, Subcommand)]
enum UtilsCommand {
    /// Format a price according to Hyperliquid tick-size and 5-sig-fig rules.
    FormatPrice {
        /// Input price string.
        #[arg(allow_hyphen_values = true)]
        price: String,
        /// Asset szDecimals metadata field.
        #[arg(long)]
        sz_decimals: u32,
        /// Format using spot market rules (8 - sz_decimals) instead of perp (6 - sz_decimals).
        #[arg(long, default_value_t = false)]
        spot: bool,
    },
    /// Format a size according to Hyperliquid lot-size rules.
    FormatSize {
        /// Input size string.
        #[arg(allow_hyphen_values = true)]
        size: String,
        /// Asset szDecimals metadata field.
        #[arg(long)]
        sz_decimals: u32,
    },
    /// Convert an IEEE-754 float to its canonical Hyperliquid wire string (8 decimals, half-even).
    FloatToWire {
        /// Floating-point number to convert.
        #[arg(allow_hyphen_values = true)]
        float: f64,
    },
    /// Encode a 128-bit unsigned integer into a 34-character 0x-prefixed CLOID.
    CloidFromInt {
        /// Unsigned 128-bit integer.
        value: u128,
    },
}

#[derive(Debug, Clone, Args)]
struct RpcArgs {
    /// Local socket address to bind (e.g., 127.0.0.1:8787).
    #[arg(long, default_value = "127.0.0.1:8787", value_name = "ADDR")]
    bind: String,

    /// Run in offline local echo mode instead of proxying upstream Hyperliquid endpoints.
    #[arg(long, default_value_t = false)]
    echo: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Commands::Info { command } => run_info(&cli.global, command).await,
        Commands::Explorer { command } => run_explorer(&cli.global, command).await,
        Commands::Subscribe { command } => run_subscribe(&cli.global, command).await,
        Commands::Sign { command } => run_sign(&cli.global, command),
        Commands::Utils { command } => run_utils(&cli.global, command),
        Commands::Rpc(args) => run_rpc(&cli.global, args).await,
        Commands::Version => run_version(&cli.global),
    }
}

// ============================================================================
// Output & Input Helpers
// ============================================================================

fn render_json<T: Serialize>(value: &T, pretty: bool) -> Result<String> {
    let s = if pretty {
        serde_json::to_string_pretty(value)?
    } else {
        serde_json::to_string(value)?
    };
    Ok(s)
}

fn write_stdout_line(line: &str) -> Result<bool> {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    match writeln!(handle, "{line}").and_then(|()| handle.flush()) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(err) => Err(HyperliquidError::Io(err)),
    }
}

fn print_json<T: Serialize>(value: &T, pretty: bool) -> Result<()> {
    let rendered = render_json(value, pretty)?;
    let _ = write_stdout_line(&rendered)?;
    Ok(())
}

fn parse_json_arg(raw: &str, label: &str) -> Result<Value> {
    let text = if raw == "-" {
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        buf
    } else {
        raw.to_owned()
    };
    serde_json::from_str::<Value>(&text)
        .map_err(|err| HyperliquidError::validation(format!("Invalid {label} JSON: {err}")))
}

/// Load `PrivateKeyWallet` strictly from `PRIVATE_KEY` environment variable and zero the
/// temporary key buffer before returning.
fn load_wallet_from_env() -> Result<PrivateKeyWallet> {
    let raw = std::env::var("PRIVATE_KEY").map_err(|_| {
        HyperliquidError::wallet(
            "PRIVATE_KEY environment variable is required (never pass private keys as CLI arguments)",
        )
    })?;
    let mut key_bytes = raw.into_bytes();
    let trimmed = std::str::from_utf8(&key_bytes)
        .map_err(|_| HyperliquidError::wallet("PRIVATE_KEY must be valid UTF-8 hex"))?
        .trim();
    if trimmed.is_empty() {
        key_bytes.fill(0);
        return Err(HyperliquidError::wallet(
            "PRIVATE_KEY environment variable is empty",
        ));
    }
    let result = PrivateKeyWallet::from_hex(trimmed);
    key_bytes.fill(0);
    result
}

// ============================================================================
// Info Subcommand
// ============================================================================

async fn run_info(global: &GlobalArgs, cmd: InfoCommand) -> Result<()> {
    let transport = global.build_http_transport()?;
    let client = InfoClient::new(transport);

    match cmd {
        InfoCommand::AllMids { dex } => {
            let params = dex.map(|d| InfoAllMidsParams { dex: Some(d) });
            let res = client.all_mids(params).await?;
            print_json(&res, global.pretty)
        }
        InfoCommand::L2Book {
            coin,
            n_sig_figs,
            mantissa,
        } => {
            let res = client
                .l2_book(InfoL2BookParams {
                    coin,
                    n_sig_figs,
                    mantissa,
                })
                .await?;
            print_json(&res, global.pretty)
        }
        InfoCommand::Meta { dex } => {
            let params = dex.map(|d| MetaParams { dex: Some(d) });
            let res = client.meta(params).await?;
            print_json(&res, global.pretty)
        }
        InfoCommand::MetaAndAssetCtxs { dex } => {
            let params = dex.map(|d| MetaAndAssetCtxsParams { dex: Some(d) });
            let res = client.meta_and_asset_ctxs(params).await?;
            print_json(&res, global.pretty)
        }
        InfoCommand::SpotMeta => {
            let res = client.spot_meta().await?;
            print_json(&res, global.pretty)
        }
        InfoCommand::ClearinghouseState { user, dex } => {
            let res = client
                .clearinghouse_state(ClearinghouseStateParams { user, dex })
                .await?;
            print_json(&res, global.pretty)
        }
        InfoCommand::OpenOrders { user, dex } => {
            let res = client.open_orders(OpenOrdersParams { user, dex }).await?;
            print_json(&res, global.pretty)
        }
        InfoCommand::UserFills {
            user,
            aggregate_by_time,
        } => {
            let res = client
                .user_fills(UserFillsParams {
                    user,
                    aggregate_by_time: aggregate_by_time.then_some(true),
                })
                .await?;
            print_json(&res, global.pretty)
        }
        InfoCommand::ExchangeStatus => {
            let res = client.exchange_status().await?;
            print_json(&res, global.pretty)
        }
        InfoCommand::Raw { json_payload } => {
            let payload = parse_json_arg(&json_payload, "info raw")?;
            let res = client.request_raw(&payload, None).await?;
            print_json(&res, global.pretty)
        }
    }
}

// ============================================================================
// Explorer Subcommand
// ============================================================================

async fn run_explorer(global: &GlobalArgs, cmd: ExplorerCommand) -> Result<()> {
    let transport = global.build_http_transport()?;
    let client = ExplorerClient::new_request(transport);

    match cmd {
        ExplorerCommand::BlockDetails { height } => {
            let res = client.block_details(height, None).await?;
            print_json(&res, global.pretty)
        }
        ExplorerCommand::TxDetails { hash } => {
            let res = client.tx_details(&hash, None).await?;
            print_json(&res, global.pretty)
        }
        ExplorerCommand::UserDetails { user } => {
            let res = client.user_details(&user, None).await?;
            print_json(&res, global.pretty)
        }
    }
}

// ============================================================================
// Subscribe Subcommand
// ============================================================================

async fn run_subscribe(global: &GlobalArgs, cmd: SubscribeCommand) -> Result<()> {
    match cmd {
        SubscribeCommand::AllMids { dex, max_events } => {
            let params = SubAllMidsParams { dex };
            stream_subscription(global, max_events, move |client, listener, opts| async move {
                client.all_mids(params, listener, opts).await
            })
            .await
        }
        SubscribeCommand::L2Book {
            coin,
            n_sig_figs,
            mantissa,
            fast,
            max_events,
        } => {
            let params = SubL2BookParams {
                coin,
                n_sig_figs,
                mantissa,
                fast: fast.then_some(true),
            };
            stream_subscription(global, max_events, move |client, listener, opts| async move {
                client.l2_book(params, listener, opts).await
            })
            .await
        }
        SubscribeCommand::Trades { coin, max_events } => {
            let params = TradesParams::new(coin);
            stream_subscription(global, max_events, move |client, listener, opts| async move {
                client.trades(params, listener, opts).await
            })
            .await
        }
        SubscribeCommand::Bbo { coin, max_events } => {
            let params = BboParams::new(coin);
            stream_subscription(global, max_events, move |client, listener, opts| async move {
                client.bbo(params, listener, opts).await
            })
            .await
        }
        SubscribeCommand::FastAssetCtxs { max_events } => {
            stream_subscription(global, max_events, move |client, listener, opts| async move {
                client.fast_asset_ctxs(listener, opts).await
            })
            .await
        }
    }
}

async fn stream_subscription<E, F, Fut>(
    global: &GlobalArgs,
    max_events: Option<u64>,
    subscribe_fn: F,
) -> Result<()>
where
    E: Serialize + Send + 'static,
    F: FnOnce(SubscriptionClient, Box<dyn Fn(E) + Send + Sync>, SubscribeOptions) -> Fut,
    Fut: Future<Output = Result<Arc<Subscription>>>,
{
    let ws = global.build_ws_transport()?;
    let client = SubscriptionClient::new(Arc::clone(&ws) as Arc<dyn hyperliquid::SubscriptionTransport>);

    let cancel = CancellationToken::new();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let sent_counter = Arc::new(AtomicU64::new(0));
    let pretty = global.pretty;

    let listener: Box<dyn Fn(E) + Send + Sync> = Box::new(move |event: E| {
        if let Some(limit) = max_events {
            let prev = sent_counter.fetch_add(1, Ordering::Relaxed);
            if prev >= limit {
                return;
            }
        }
        match render_json(&event, pretty) {
            Ok(line) => {
                let _ = tx.send(line);
            }
            Err(err) => {
                eprintln!("warning: failed to serialize subscription event: {err}");
            }
        }
    });

    let opts = SubscribeOptions {
        cancel: Some(cancel.clone()),
        on_error: None,
        on_decode_error: Some(Arc::new(|err: &HyperliquidError| {
            eprintln!("warning: subscription decode error: {err}");
        })),
    };

    let sub_fut = subscribe_fn(client, listener, opts);
    tokio::pin!(sub_fut);

    let sub = tokio::select! {
        biased;
        sig = tokio::signal::ctrl_c() => {
            let _ = sig;
            cancel.cancel();
            let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, ws.close()).await;
            return Ok(());
        }
        res = &mut sub_fut => match res {
            Ok(sub) => sub,
            Err(err) => {
                cancel.cancel();
                let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, ws.close()).await;
                return Err(err);
            }
        }
    };

    let failure_signal = sub.failure_signal();
    let mut received: u64 = 0;
    let mut stream_err: Option<HyperliquidError> = None;

    if max_events != Some(0) {
        loop {
            tokio::select! {
                biased;
                sig = tokio::signal::ctrl_c() => {
                    let _ = sig;
                    break;
                }
                maybe_line = rx.recv() => {
                    match maybe_line {
                        Some(line) => {
                            match write_stdout_line(&line) {
                                Ok(true) => {}
                                Ok(false) => break, // stdout broken pipe
                                Err(err) => {
                                    stream_err = Some(err);
                                    break;
                                }
                            }
                            received += 1;
                            if max_events.is_some_and(|limit| received >= limit) {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                _ = failure_signal.cancelled() => {
                    let reason = sub
                        .failure_reason()
                        .unwrap_or_else(|| "WebSocket subscription failed".to_owned());
                    stream_err = Some(HyperliquidError::ws_request(reason, None));
                    break;
                }
            }
        }
    }

    cancel.cancel();
    let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, sub.unsubscribe()).await;
    let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, ws.close()).await;

    match stream_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

// ============================================================================
// Sign Subcommand
// ============================================================================

fn run_sign(global: &GlobalArgs, cmd: SignCommand) -> Result<()> {
    match cmd {
        SignCommand::L1Hash {
            action_json,
            nonce,
            vault,
            expires_after,
        } => {
            let action = parse_json_arg(&action_json, "L1 action")?;
            let action_hash =
                create_l1_action_hash_bytes(&action, nonce, vault.as_deref(), expires_after)?;
            let action_hash_hex = bytes32_to_hex0x(&action_hash);
            let agent_digest = create_l1_agent_digest_hex(&action_hash, global.testnet);

            let mut out = serde_json::Map::new();
            out.insert("actionHash".to_owned(), json!(action_hash_hex));
            out.insert("agentDigest".to_owned(), json!(agent_digest));
            out.insert(
                "network".to_owned(),
                json!(if global.testnet { "testnet" } else { "mainnet" }),
            );
            out.insert("nonce".to_owned(), json!(nonce));
            if let Some(v) = vault {
                out.insert("vaultAddress".to_owned(), json!(v));
            }
            if let Some(exp) = expires_after {
                out.insert("expiresAfter".to_owned(), json!(exp));
            }
            print_json(&Value::Object(out), global.pretty)
        }
        SignCommand::L1Sign {
            action_json,
            nonce,
            vault,
            expires_after,
        } => {
            let action = parse_json_arg(&action_json, "L1 action")?;
            let wallet = load_wallet_from_env()?;
            let action_hash =
                create_l1_action_hash_bytes(&action, nonce, vault.as_deref(), expires_after)?;
            let action_hash_hex = bytes32_to_hex0x(&action_hash);
            let agent_digest = create_l1_agent_digest_hex(&action_hash, global.testnet);
            let signature = sign_l1_action_hash(&wallet, &action_hash, global.testnet)?;

            let mut out = serde_json::Map::new();
            out.insert("address".to_owned(), json!(wallet.address()));
            out.insert("addressChecksum".to_owned(), json!(wallet.address_checksum()));
            out.insert(
                "network".to_owned(),
                json!(if global.testnet { "testnet" } else { "mainnet" }),
            );
            out.insert("nonce".to_owned(), json!(nonce));
            if let Some(v) = vault {
                out.insert("vaultAddress".to_owned(), json!(v));
            }
            if let Some(exp) = expires_after {
                out.insert("expiresAfter".to_owned(), json!(exp));
            }
            out.insert("actionHash".to_owned(), json!(action_hash_hex));
            out.insert("agentDigest".to_owned(), json!(agent_digest));
            out.insert("signature".to_owned(), serde_json::to_value(&signature)?);
            print_json(&Value::Object(out), global.pretty)
        }
        SignCommand::Address => {
            let wallet = load_wallet_from_env()?;
            let out = json!({
                "address": wallet.address(),
                "addressChecksum": wallet.address_checksum(),
            });
            print_json(&out, global.pretty)
        }
        SignCommand::Kat => {
            verify_secp256k1_kat()?;
            let out = json!({
                "status": "OK",
                "check": "secp256k1_kat",
            });
            print_json(&out, global.pretty)
        }
    }
}

// ============================================================================
// Utils Subcommand
// ============================================================================

fn run_utils(global: &GlobalArgs, cmd: UtilsCommand) -> Result<()> {
    match cmd {
        UtilsCommand::FormatPrice {
            price,
            sz_decimals,
            spot,
        } => {
            let market = if spot {
                MarketType::Spot
            } else {
                MarketType::Perp
            };
            let formatted = format_price(&price, sz_decimals, market)?;
            let out = json!({
                "input": price,
                "formatted": formatted,
                "szDecimals": sz_decimals,
                "market": if spot { "spot" } else { "perp" },
            });
            print_json(&out, global.pretty)
        }
        UtilsCommand::FormatSize { size, sz_decimals } => {
            let formatted = format_size(&size, sz_decimals)?;
            let out = json!({
                "input": size,
                "formatted": formatted,
                "szDecimals": sz_decimals,
            });
            print_json(&out, global.pretty)
        }
        UtilsCommand::FloatToWire { float } => {
            let wire = float_to_wire(float)?;
            let out = json!({
                "input": float,
                "wire": wire,
            });
            print_json(&out, global.pretty)
        }
        UtilsCommand::CloidFromInt { value } => {
            let cloid = cloid_from_int(value);
            let out = json!({
                "input": value.to_string(),
                "cloid": cloid,
            });
            print_json(&out, global.pretty)
        }
    }
}

// ============================================================================
// Version Subcommand
// ============================================================================

fn version_payload() -> Value {
    json!({
        "package": env!("CARGO_PKG_NAME"),
        "version": env!("CARGO_PKG_VERSION"),
        "description": env!("CARGO_PKG_DESCRIPTION"),
        "parityTarget": "@bloxwap/hyperliquid",
        "endpoints": {
            "mainnetApiUrl": MAINNET_API_URL,
            "testnetApiUrl": TESTNET_API_URL,
            "mainnetRpcUrl": MAINNET_RPC_URL,
            "testnetRpcUrl": TESTNET_RPC_URL,
            "mainnetWsUrl": MAINNET_API_WS_URL,
            "testnetWsUrl": TESTNET_API_WS_URL,
        },
        "sdkParity": {
            "infoMethods": 91,
            "explorerMethods": 5,
            "subscriptionMethods": 32,
            "signing": [
                "secp256k1_kat",
                "l1_msgpack_keccak",
                "eip712_agent",
                "user_signed",
                "multi_sig",
                "nonce_manager"
            ],
            "transports": [
                "http",
                "websocket",
                "info_cache",
                "hedged",
                "split",
                "multi_ws",
                "rate_limiter"
            ],
            "utils": [
                "format_price",
                "format_size",
                "float_to_wire",
                "cloid_from_int",
                "symbol_converter"
            ]
        }
    })
}

fn run_version(global: &GlobalArgs) -> Result<()> {
    print_json(&version_payload(), global.pretty)
}

// ============================================================================
// Local HTTP / WebSocket RPC Proxy & Echo Server
// ============================================================================

struct RpcServerState {
    echo: bool,
    pretty: bool,
    is_testnet: bool,
    api_url: String,
    rpc_url: String,
    ws_url: String,
    timeout_ms: Option<u64>,
    http_transport: Option<Arc<HttpTransport>>,
    info_client: Option<InfoClient>,
}

/// Replays already-read HTTP handshake bytes before reading directly from the underlying `TcpStream`,
/// allowing unified HTTP/1.1 + WebSocket upgrade dispatch on a single port.
struct PrefixedStream {
    prefix: Vec<u8>,
    pos: usize,
    inner: TcpStream,
}

impl PrefixedStream {
    fn new(prefix: Vec<u8>, inner: TcpStream) -> Self {
        Self {
            prefix,
            pos: 0,
            inner,
        }
    }
}

impl AsyncRead for PrefixedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.pos < self.prefix.len() {
            let remaining = &self.prefix[self.pos..];
            let to_copy = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..to_copy]);
            self.pos += to_copy;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PrefixedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn run_rpc(global: &GlobalArgs, args: RpcArgs) -> Result<()> {
    let (http_transport, info_client, is_testnet, api_url, rpc_url) = if args.echo {
        let is_testnet = global.testnet;
        let api_url = global.api_url.clone().unwrap_or_else(|| {
            if is_testnet {
                TESTNET_API_URL.to_owned()
            } else {
                MAINNET_API_URL.to_owned()
            }
        });
        let rpc_url = global.rpc_url.clone().unwrap_or_else(|| {
            if is_testnet {
                TESTNET_RPC_URL.to_owned()
            } else {
                MAINNET_RPC_URL.to_owned()
            }
        });
        (None, None, is_testnet, api_url, rpc_url)
    } else {
        let transport = global.build_http_transport()?;
        let is_testnet = transport.is_testnet();
        let api_url = transport.api_url().to_owned();
        let rpc_url = transport.rpc_url().to_owned();
        let info = InfoClient::new(Arc::clone(&transport) as Arc<dyn RequestTransport>);
        (Some(transport), Some(info), is_testnet, api_url, rpc_url)
    };

    let ws_url = global.resolved_ws_url(is_testnet);
    let state = Arc::new(RpcServerState {
        echo: args.echo,
        pretty: global.pretty,
        is_testnet,
        api_url: api_url.clone(),
        rpc_url: rpc_url.clone(),
        ws_url: ws_url.clone(),
        timeout_ms: global.timeout_opt(),
        http_transport,
        info_client,
    });

    let listener = TcpListener::bind(&args.bind).await?;
    let local_addr = listener.local_addr()?;

    let banner = json!({
        "status": "listening",
        "bind": local_addr.to_string(),
        "mode": if state.echo { "echo" } else { "proxy" },
        "network": if state.is_testnet { "testnet" } else { "mainnet" },
        "routes": ["GET /health", "POST /info", "POST /explorer", "GET /ws"],
        "upstream": {
            "apiUrl": redact_url(&api_url),
            "rpcUrl": redact_url(&rpc_url),
            "wsUrl": redact_url(&ws_url),
        }
    });
    print_json(&banner, global.pretty)?;

    let shutdown = CancellationToken::new();
    serve_rpc_listener(listener, state, shutdown, true).await
}

/// Strip userinfo, query parameters, and fragments from a URL before exposing it in
/// health checks, banners, or error messages.
fn redact_url(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut parsed) => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => "<redacted>".to_owned(),
    }
}

/// Sanitize upstream URL credentials out of error strings before sending to callers.
fn sanitize_upstream_error(err_text: &str, urls: &[&str]) -> String {
    let mut out = err_text.to_owned();
    for raw in urls {
        if !raw.is_empty() && out.contains(raw) {
            out = out.replace(raw, &redact_url(raw));
        }
    }
    out
}

/// Validate the HTTP `Host` header against the bound socket address to block DNS rebinding.
fn is_allowed_host(host_header: &str, local_addr: SocketAddr) -> bool {
    let trimmed = host_header.trim();
    if trimmed.is_empty() {
        return false;
    }
    let port = local_addr.port();
    let (host, header_port) = if let Some(rest) = trimmed.strip_prefix('[') {
        match rest.split_once(']') {
            Some((ipv6, suffix)) => {
                if suffix.is_empty() {
                    (format!("[{ipv6}]"), None)
                } else if let Some(p) = suffix.strip_prefix(':') {
                    match p.parse::<u16>() {
                        Ok(n) => (format!("[{ipv6}]"), Some(n)),
                        Err(_) => return false,
                    }
                } else {
                    return false;
                }
            }
            None => return false,
        }
    } else if let Some((h, p)) = trimmed.rsplit_once(':') {
        match p.parse::<u16>() {
            Ok(n) => (h.to_ascii_lowercase(), Some(n)),
            Err(_) => return false,
        }
    } else {
        (trimmed.to_ascii_lowercase(), None)
    };

    if let Some(hp) = header_port {
        if hp != port {
            return false;
        }
    } else if port != 80 {
        return false;
    }

    let bound_ip = local_addr.ip();
    if bound_ip.is_loopback() || bound_ip.is_unspecified() {
        matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]")
    } else {
        let expected = match bound_ip {
            std::net::IpAddr::V4(v4) => v4.to_string(),
            std::net::IpAddr::V6(v6) => format!("[{v6}]"),
        };
        host == expected
    }
}

/// Validate optional `Origin` header on HTTP requests (cross-origin browser requests are rejected).
fn is_allowed_http_origin(origin: &str, local_addr: SocketAddr) -> bool {
    let Ok(parsed) = url::Url::parse(origin.trim()) else {
        return false;
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let origin_port = parsed.port_or_known_default();
    if origin_port != Some(local_addr.port()) {
        return false;
    }
    let host_port = format!("{host}:{}", local_addr.port());
    is_allowed_host(&host_port, local_addr)
}

fn is_json_content_type(ct: Option<&str>) -> bool {
    let Some(raw) = ct else {
        return false;
    };
    raw.split(';')
        .next()
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
}

fn rpc_ws_config() -> WebSocketConfig {
    let mut cfg = WebSocketConfig::default();
    cfg.max_message_size = Some(MAX_WS_MESSAGE_BYTES);
    cfg.max_frame_size = Some(MAX_WS_FRAME_BYTES);
    cfg
}

async fn serve_rpc_listener(
    listener: TcpListener,
    state: Arc<RpcServerState>,
    shutdown: CancellationToken,
    listen_ctrl_c: bool,
) -> Result<()> {
    let local_addr = listener.local_addr()?;
    let conn_limit = Arc::new(Semaphore::new(MAX_RPC_CONNECTIONS));
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            _ = async {
                if listen_ctrl_c {
                    let _ = tokio::signal::ctrl_c().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                shutdown.cancel();
                break;
            }
            accept_res = listener.accept() => {
                let (mut stream, _peer) = match accept_res {
                    Ok(pair) => pair,
                    Err(err) => {
                        eprintln!("warning: rpc accept error: {err}");
                        continue;
                    }
                };
                let Ok(permit) = Arc::clone(&conn_limit).try_acquire_owned() else {
                    let _ = send_http_json(
                        &mut stream,
                        503,
                        "Service Unavailable",
                        &json!({ "error": "RPC connection limit reached" }),
                        state.pretty,
                    )
                    .await;
                    continue;
                };
                let _ = stream.set_nodelay(true);
                let effective_addr = stream.local_addr().unwrap_or(local_addr);
                let conn_state = Arc::clone(&state);
                let conn_shutdown = shutdown.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Err(err) =
                        handle_rpc_connection(stream, effective_addr, conn_state, conn_shutdown).await
                    {
                        eprintln!("warning: rpc connection error: {err}");
                    }
                });
            }
        }
    }
    Ok(())
}

async fn handle_rpc_connection(
    mut stream: TcpStream,
    local_addr: SocketAddr,
    state: Arc<RpcServerState>,
    shutdown: CancellationToken,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + HTTP_READ_TIMEOUT;
    let mut raw = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        let read_res = tokio::time::timeout_at(deadline, stream.read(&mut chunk)).await;
        let n = match read_res {
            Ok(Ok(0)) => return Ok(()),
            Ok(Ok(n)) => n,
            Ok(Err(err)) => return Err(HyperliquidError::Io(err)),
            Err(_) => {
                let _ = send_http_json(
                    &mut stream,
                    408,
                    "Request Timeout",
                    &json!({ "error": "Timed out reading HTTP headers" }),
                    state.pretty,
                )
                .await;
                return Ok(());
            }
        };
        raw.extend_from_slice(&chunk[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if raw.len() > MAX_HTTP_HEADER_BYTES {
            let _ = send_http_json(
                &mut stream,
                431,
                "Request Header Fields Too Large",
                &json!({ "error": "HTTP headers exceed 64 KiB limit" }),
                state.pretty,
            )
            .await;
            return Ok(());
        }
    };

    let (method, path, content_length, is_ws_upgrade, is_chunked, host, origin, content_type) = {
        let head_str = match std::str::from_utf8(&raw[..header_end]) {
            Ok(s) => s,
            Err(_) => {
                let _ = send_http_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({ "error": "HTTP headers must be valid UTF-8" }),
                    state.pretty,
                )
                .await;
                return Ok(());
            }
        };

        let mut lines = head_str.split("\r\n");
        let Some(request_line) = lines.next() else {
            return Ok(());
        };
        let mut parts = request_line.split_whitespace();
        let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
            let _ = send_http_json(
                &mut stream,
                400,
                "Bad Request",
                &json!({ "error": "Malformed HTTP request line" }),
                state.pretty,
            )
            .await;
            return Ok(());
        };
        let path = target.split('?').next().unwrap_or(target).to_owned();
        let method = method.to_owned();

        let mut content_length: Option<usize> = None;
        let mut is_ws_upgrade = false;
        let mut is_chunked = false;
        let mut host: Option<String> = None;
        let mut origin: Option<String> = None;
        let mut content_type: Option<String> = None;
        for line in lines {
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                let name_lower = name.trim().to_ascii_lowercase();
                let val = value.trim();
                match name_lower.as_str() {
                    "content-length" => {
                        if content_length.is_some() {
                            let _ = send_http_json(
                                &mut stream,
                                400,
                                "Bad Request",
                                &json!({ "error": "Duplicate Content-Length header" }),
                                state.pretty,
                            )
                            .await;
                            return Ok(());
                        }
                        content_length = match val.parse::<usize>() {
                            Ok(n) => Some(n),
                            Err(_) => {
                                let _ = send_http_json(
                                    &mut stream,
                                    400,
                                    "Bad Request",
                                    &json!({ "error": "Invalid Content-Length header" }),
                                    state.pretty,
                                )
                                .await;
                                return Ok(());
                            }
                        };
                    }
                    "upgrade" if val.eq_ignore_ascii_case("websocket") => {
                        is_ws_upgrade = true;
                    }
                    "transfer-encoding" => {
                        if val.eq_ignore_ascii_case("chunked") {
                            is_chunked = true;
                        } else {
                            let _ = send_http_json(
                                &mut stream,
                                400,
                                "Bad Request",
                                &json!({ "error": "Unsupported Transfer-Encoding" }),
                                state.pretty,
                            )
                            .await;
                            return Ok(());
                        }
                    }
                    "host" => {
                        if host.is_some() {
                            let _ = send_http_json(
                                &mut stream,
                                400,
                                "Bad Request",
                                &json!({ "error": "Duplicate Host header" }),
                                state.pretty,
                            )
                            .await;
                            return Ok(());
                        }
                        host = Some(val.to_owned());
                    }
                    "origin" => {
                        if origin.is_some() {
                            let _ = send_http_json(
                                &mut stream,
                                400,
                                "Bad Request",
                                &json!({ "error": "Duplicate Origin header" }),
                                state.pretty,
                            )
                            .await;
                            return Ok(());
                        }
                        origin = Some(val.to_owned());
                    }
                    "content-type" => {
                        if content_type.is_some() {
                            let _ = send_http_json(
                                &mut stream,
                                400,
                                "Bad Request",
                                &json!({ "error": "Duplicate Content-Type header" }),
                                state.pretty,
                            )
                            .await;
                            return Ok(());
                        }
                        content_type = Some(val.to_owned());
                    }
                    _ => {}
                }
            }
        }
        (
            method,
            path,
            content_length.unwrap_or(0),
            is_ws_upgrade,
            is_chunked,
            host,
            origin,
            content_type,
        )
    };

    // Enforce Host header validation to prevent DNS rebinding against localhost proxy.
    let Some(host_val) = host.as_deref() else {
        let _ = send_http_json(
            &mut stream,
            400,
            "Bad Request",
            &json!({ "error": "Missing Host header" }),
            state.pretty,
        )
        .await;
        return Ok(());
    };
    if !is_allowed_host(host_val, local_addr) {
        let _ = send_http_json(
            &mut stream,
            403,
            "Forbidden",
            &json!({ "error": "Disallowed Host header" }),
            state.pretty,
        )
        .await;
        return Ok(());
    }

    if method == "GET" && is_ws_upgrade {
        if origin.is_some() {
            let _ = send_http_json(
                &mut stream,
                403,
                "Forbidden",
                &json!({ "error": "Browser Origin header is rejected on WebSocket /ws" }),
                state.pretty,
            )
            .await;
            return Ok(());
        }
        if path != "/ws" && path != "/" {
            let _ = send_http_json(
                &mut stream,
                404,
                "Not Found",
                &json!({ "error": "WebSocket endpoint is available at /ws" }),
                state.pretty,
            )
            .await;
            return Ok(());
        }
        let prefixed = PrefixedStream::new(raw, stream);
        return handle_ws_session(prefixed, state, shutdown).await;
    }

    if let Some(ref origin_val) = origin {
        if !is_allowed_http_origin(origin_val, local_addr) {
            let _ = send_http_json(
                &mut stream,
                403,
                "Forbidden",
                &json!({ "error": "Cross-origin requests are forbidden" }),
                state.pretty,
            )
            .await;
            return Ok(());
        }
    }

    if is_chunked {
        let _ = send_http_json(
            &mut stream,
            501,
            "Not Implemented",
            &json!({ "error": "Chunked transfer encoding is not supported; send Content-Length" }),
            state.pretty,
        )
        .await;
        return Ok(());
    }

    if content_length > MAX_HTTP_BODY_BYTES {
        let _ = send_http_json(
            &mut stream,
            413,
            "Payload Too Large",
            &json!({ "error": "Request body exceeds 4 MiB limit" }),
            state.pretty,
        )
        .await;
        return Ok(());
    }

    let mut body = raw.split_off(header_end);
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let to_read = remaining.min(chunk.len());
        let read_res =
            tokio::time::timeout_at(deadline, stream.read(&mut chunk[..to_read])).await;
        match read_res {
            Ok(Ok(0)) => {
                let _ = send_http_json(
                    &mut stream,
                    400,
                    "Bad Request",
                    &json!({ "error": "Unexpected EOF while reading request body" }),
                    state.pretty,
                )
                .await;
                return Ok(());
            }
            Ok(Ok(n)) => body.extend_from_slice(&chunk[..n]),
            Ok(Err(err)) => return Err(HyperliquidError::Io(err)),
            Err(_) => {
                let _ = send_http_json(
                    &mut stream,
                    408,
                    "Request Timeout",
                    &json!({ "error": "Timed out reading HTTP body" }),
                    state.pretty,
                )
                .await;
                return Ok(());
            }
        }
    }
    body.truncate(content_length);

    match (method.as_str(), path.as_str()) {
        ("GET", "/health") => {
            let payload = json!({
                "ok": true,
                "mode": if state.echo { "echo" } else { "proxy" },
                "network": if state.is_testnet { "testnet" } else { "mainnet" },
                "apiUrl": redact_url(&state.api_url),
                "rpcUrl": redact_url(&state.rpc_url),
                "wsUrl": redact_url(&state.ws_url),
            });
            send_http_json(&mut stream, 200, "OK", &payload, state.pretty).await
        }
        ("POST", "/info") => {
            if !is_json_content_type(content_type.as_deref()) {
                return send_http_json(
                    &mut stream,
                    415,
                    "Unsupported Media Type",
                    &json!({ "error": "Content-Type must be application/json" }),
                    state.pretty,
                )
                .await;
            }
            let req_json: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(err) => {
                    return send_http_json(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({ "error": format!("Invalid JSON body: {err}") }),
                        state.pretty,
                    )
                    .await;
                }
            };
            if req_json.get("type").and_then(Value::as_str) == Some("fileSnapshot") {
                return send_http_json(
                    &mut stream,
                    403,
                    "Forbidden",
                    &json!({ "error": "RPC type \"fileSnapshot\" is blocked" }),
                    state.pretty,
                )
                .await;
            }
            if state.echo {
                let echoed = json!({
                    "echo": true,
                    "endpoint": "info",
                    "payload": req_json,
                });
                return send_http_json(&mut stream, 200, "OK", &echoed, state.pretty).await;
            }
            let Some(info) = &state.info_client else {
                return send_http_json(
                    &mut stream,
                    500,
                    "Internal Server Error",
                    &json!({ "error": "Info client not initialized" }),
                    state.pretty,
                )
                .await;
            };
            match info.request_raw(&req_json, None).await {
                Ok(resp) => send_http_json(&mut stream, 200, "OK", &resp, state.pretty).await,
                Err(err) => {
                    let safe_err = sanitize_upstream_error(
                        &err.to_string(),
                        &[&state.api_url, &state.rpc_url, &state.ws_url],
                    );
                    send_http_json(
                        &mut stream,
                        502,
                        "Bad Gateway",
                        &json!({ "error": safe_err }),
                        state.pretty,
                    )
                    .await
                }
            }
        }
        ("POST", "/explorer") => {
            if !is_json_content_type(content_type.as_deref()) {
                return send_http_json(
                    &mut stream,
                    415,
                    "Unsupported Media Type",
                    &json!({ "error": "Content-Type must be application/json" }),
                    state.pretty,
                )
                .await;
            }
            let req_json: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(err) => {
                    return send_http_json(
                        &mut stream,
                        400,
                        "Bad Request",
                        &json!({ "error": format!("Invalid JSON body: {err}") }),
                        state.pretty,
                    )
                    .await;
                }
            };
            if state.echo {
                let echoed = json!({
                    "echo": true,
                    "endpoint": "explorer",
                    "payload": req_json,
                });
                return send_http_json(&mut stream, 200, "OK", &echoed, state.pretty).await;
            }
            let Some(http) = &state.http_transport else {
                return send_http_json(
                    &mut stream,
                    500,
                    "Internal Server Error",
                    &json!({ "error": "HTTP transport not initialized" }),
                    state.pretty,
                )
                .await;
            };
            match http.request(Endpoint::Explorer, &req_json, None).await {
                Ok(resp) => send_http_json(&mut stream, 200, "OK", &resp, state.pretty).await,
                Err(err) => {
                    let safe_err = sanitize_upstream_error(
                        &err.to_string(),
                        &[&state.api_url, &state.rpc_url, &state.ws_url],
                    );
                    send_http_json(
                        &mut stream,
                        502,
                        "Bad Gateway",
                        &json!({ "error": safe_err }),
                        state.pretty,
                    )
                    .await
                }
            }
        }
        _ => {
            send_http_json(
                &mut stream,
                404,
                "Not Found",
                &json!({
                    "error": format!("Unknown route: {method} {path}"),
                    "routes": ["GET /health", "POST /info", "POST /explorer", "GET /ws"],
                }),
                state.pretty,
            )
            .await
        }
    }
}

async fn send_http_json(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    payload: &Value,
    pretty: bool,
) -> Result<()> {
    let body = render_json(payload, pretty)?;
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let write_all = async {
        stream.write_all(header.as_bytes()).await?;
        stream.write_all(body.as_bytes()).await?;
        stream.flush().await
    };
    tokio::time::timeout(WS_WRITE_TIMEOUT, write_all)
        .await
        .map_err(|_| HyperliquidError::transport("HTTP response write timed out"))??;
    Ok(())
}

fn is_blocked_ws_client_frame(text: &str) -> bool {
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    if val.get("type").and_then(Value::as_str) == Some("fileSnapshot") {
        return true;
    }
    val.get("request")
        .and_then(|r| r.get("payload"))
        .and_then(|p| p.get("type"))
        .and_then(Value::as_str)
        == Some("fileSnapshot")
}

async fn handle_ws_session(
    stream: PrefixedStream,
    state: Arc<RpcServerState>,
    shutdown: CancellationToken,
) -> Result<()> {
    let ws_cfg = rpc_ws_config();
    let mut client_ws = tokio_tungstenite::accept_async_with_config(stream, Some(ws_cfg))
        .await
        .map_err(|err| HyperliquidError::transport(format!("WebSocket handshake failed: {err}")))?;

    if state.echo {
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {
                    let _ = client_ws.send(Message::Close(Some(CloseFrame {
                        code: CloseCode::Normal,
                        reason: "server shutdown".into(),
                    }))).await;
                    break;
                }
                msg = client_ws.next() => match msg {
                    Some(Ok(Message::Text(text))) => {
                        let reply = match serde_json::from_str::<Value>(text.as_str()) {
                            Ok(val) if val.get("method").and_then(Value::as_str) == Some("ping") => {
                                r#"{"channel":"pong"}"#.to_owned()
                            }
                            Ok(val) => render_json(&json!({ "channel": "echo", "data": val }), false)?,
                            Err(_) => text.to_string(),
                        };
                        if !matches!(
                            tokio::time::timeout(
                                WS_WRITE_TIMEOUT,
                                client_ws.send(Message::Text(reply.into())),
                            )
                            .await,
                            Ok(Ok(()))
                        ) {
                            break;
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        if !matches!(
                            tokio::time::timeout(
                                WS_WRITE_TIMEOUT,
                                client_ws.send(Message::Binary(bin)),
                            )
                            .await,
                            Ok(Ok(()))
                        ) {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if !matches!(
                            tokio::time::timeout(
                                WS_WRITE_TIMEOUT,
                                client_ws.send(Message::Pong(payload)),
                            )
                            .await,
                            Ok(Ok(()))
                        ) {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Frame(_))) => {}
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                }
            }
        }
        return Ok(());
    }

    let dial_timeout = Duration::from_millis(state.timeout_ms.unwrap_or(10_000));
    let upstream_res = tokio::time::timeout(
        dial_timeout,
        tokio_tungstenite::connect_async_with_config(&state.ws_url, Some(ws_cfg), false),
    )
    .await;
    let upstream_ws = match upstream_res {
        Ok(Ok((ws, _))) => ws,
        Ok(Err(err)) => {
            let safe_err = sanitize_upstream_error(
                &err.to_string(),
                &[&state.api_url, &state.rpc_url, &state.ws_url],
            );
            let _ = tokio::time::timeout(
                WS_WRITE_TIMEOUT,
                client_ws.send(Message::Close(Some(CloseFrame {
                    code: CloseCode::Error,
                    reason: "upstream dial error".into(),
                }))),
            )
            .await;
            return Err(HyperliquidError::transport(format!(
                "Upstream WebSocket dial failed: {safe_err}"
            )));
        }
        Err(_) => {
            let _ = client_ws
                .send(Message::Close(Some(CloseFrame {
                    code: CloseCode::Error,
                    reason: "upstream dial timed out".into(),
                })))
                .await;
            return Err(HyperliquidError::transport(
                "Upstream WebSocket dial timed out",
            ));
        }
    };

    let (mut client_sink, mut client_source) = client_ws.split();
    let (mut upstream_sink, mut upstream_source) = upstream_ws.split();

    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {
                let _ = client_sink.send(Message::Close(Some(CloseFrame {
                    code: CloseCode::Normal,
                    reason: "server shutdown".into(),
                }))).await;
                let _ = upstream_sink.send(Message::Close(Some(CloseFrame {
                    code: CloseCode::Normal,
                    reason: "proxy shutdown".into(),
                }))).await;
                break;
            }
            from_client = client_source.next() => match from_client {
                Some(Ok(Message::Text(t))) => {
                    if is_blocked_ws_client_frame(t.as_str()) {
                        let err_frame = r#"{"channel":"error","data":"fileSnapshot RPC is blocked by hyperliquid rpc proxy"}"#;
                        if !matches!(
                            tokio::time::timeout(
                                WS_WRITE_TIMEOUT,
                                client_sink.send(Message::Text(err_frame.into())),
                            )
                            .await,
                            Ok(Ok(()))
                        ) {
                            break;
                        }
                        continue;
                    }
                    if !matches!(tokio::time::timeout(WS_WRITE_TIMEOUT, upstream_sink.send(Message::Text(t))).await, Ok(Ok(()))) {
                        break;
                    }
                }
                Some(Ok(Message::Binary(b))) => {
                    if !matches!(tokio::time::timeout(WS_WRITE_TIMEOUT, upstream_sink.send(Message::Binary(b))).await, Ok(Ok(()))) {
                        break;
                    }
                }
                Some(Ok(Message::Ping(p))) => {
                    if !matches!(tokio::time::timeout(WS_WRITE_TIMEOUT, upstream_sink.send(Message::Ping(p))).await, Ok(Ok(()))) {
                        break;
                    }
                }
                Some(Ok(Message::Pong(p))) => {
                    if !matches!(tokio::time::timeout(WS_WRITE_TIMEOUT, upstream_sink.send(Message::Pong(p))).await, Ok(Ok(()))) {
                        break;
                    }
                }
                Some(Ok(Message::Close(frame))) => {
                    let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, upstream_sink.send(Message::Close(frame))).await;
                    break;
                }
                Some(Ok(Message::Frame(_))) => {}
                Some(Err(_)) | None => break,
            },
            from_upstream = upstream_source.next() => match from_upstream {
                Some(Ok(Message::Text(t))) => {
                    if !matches!(tokio::time::timeout(WS_WRITE_TIMEOUT, client_sink.send(Message::Text(t))).await, Ok(Ok(()))) {
                        break;
                    }
                }
                Some(Ok(Message::Binary(b))) => {
                    if !matches!(tokio::time::timeout(WS_WRITE_TIMEOUT, client_sink.send(Message::Binary(b))).await, Ok(Ok(()))) {
                        break;
                    }
                }
                Some(Ok(Message::Ping(p))) => {
                    if !matches!(tokio::time::timeout(WS_WRITE_TIMEOUT, client_sink.send(Message::Ping(p))).await, Ok(Ok(()))) {
                        break;
                    }
                }
                Some(Ok(Message::Pong(p))) => {
                    if !matches!(tokio::time::timeout(WS_WRITE_TIMEOUT, client_sink.send(Message::Pong(p))).await, Ok(Ok(()))) {
                        break;
                    }
                }
                Some(Ok(Message::Close(frame))) => {
                    let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, client_sink.send(Message::Close(frame))).await;
                    break;
                }
                Some(Ok(Message::Frame(_))) => {}
                Some(Err(_)) | None => break,
            }
        }
    }

    Ok(())
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_global_flags_before_and_after_subcommands() {
        let cli = Cli::try_parse_from([
            "hyperliquid",
            "--testnet",
            "--pretty",
            "--timeout-ms",
            "5000",
            "--api-url",
            "http://127.0.0.1:8787",
            "--rpc-url",
            "http://127.0.0.1:8788",
            "--ws-url",
            "ws://127.0.0.1:8787/ws",
            "info",
            "all-mids",
            "--dex",
            "xyz",
        ])
        .unwrap();
        assert!(cli.global.testnet);
        assert!(cli.global.pretty);
        assert_eq!(cli.global.timeout_ms, 5000);
        assert_eq!(cli.global.api_url.as_deref(), Some("http://127.0.0.1:8787"));
        assert_eq!(cli.global.rpc_url.as_deref(), Some("http://127.0.0.1:8788"));
        assert_eq!(
            cli.global.ws_url.as_deref(),
            Some("ws://127.0.0.1:8787/ws")
        );

        let cli_after = Cli::try_parse_from([
            "hyperliquid",
            "utils",
            "format-price",
            "97123.4567",
            "--sz-decimals",
            "2",
            "--spot",
            "--pretty",
        ])
        .unwrap();
        assert!(cli_after.global.pretty);
    }

    #[test]
    fn sign_l1_sign_rejects_private_key_cli_flag() {
        let res = Cli::try_parse_from([
            "hyperliquid",
            "sign",
            "l1-sign",
            r#"{"type":"order"}"#,
            "--nonce",
            "1",
            "--private-key",
            "0x1111111111111111111111111111111111111111111111111111111111111111",
        ]);
        assert!(res.is_err());
    }

    #[test]
    fn utils_commands_and_kat_succeed() {
        assert_eq!(format_price("12345.6789", 2, MarketType::Perp).unwrap(), "12345");
        assert_eq!(format_price("0.00123456", 2, MarketType::Spot).unwrap(), "0.001234");
        assert_eq!(format_size("1.23456", 3).unwrap(), "1.234");
        assert_eq!(float_to_wire(100.25).unwrap(), "100.25");
        assert_eq!(
            cloid_from_int(42),
            "0x0000000000000000000000000000002a"
        );
        verify_secp256k1_kat().unwrap();
    }

    #[tokio::test]
    async fn rpc_echo_mode_handles_http_and_ws() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();

        let state = Arc::new(RpcServerState {
            echo: true,
            pretty: false,
            is_testnet: true,
            api_url: TESTNET_API_URL.to_owned(),
            rpc_url: TESTNET_RPC_URL.to_owned(),
            ws_url: TESTNET_API_WS_URL.to_owned(),
            timeout_ms: Some(5000),
            http_transport: None,
            info_client: None,
        });

        let server_shutdown = shutdown.clone();
        let server_task = tokio::spawn(async move {
            let _ = serve_rpc_listener(listener, state, server_shutdown, false).await;
        });

        // 1. HTTP GET /health
        let client = reqwest::Client::new();
        let health_bytes = client
            .get(format!("http://{addr}/health"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let health: Value = serde_json::from_slice(&health_bytes).unwrap();
        assert_eq!(health["ok"], true);
        assert_eq!(health["mode"], "echo");
        assert_eq!(health["network"], "testnet");

        // 2. HTTP POST /info echo
        let info_bytes = client
            .post(format!("http://{addr}/info"))
            .header("Content-Type", "application/json")
            .body(serde_json::to_vec(&json!({ "type": "allMids" })).unwrap())
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let info_resp: Value = serde_json::from_slice(&info_bytes).unwrap();
        assert_eq!(info_resp["echo"], true);
        assert_eq!(info_resp["endpoint"], "info");
        assert_eq!(info_resp["payload"]["type"], "allMids");

        // 3. WebSocket /ws ping -> pong & JSON echo
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
            .await
            .unwrap();
        ws.send(Message::Text(r#"{"method":"ping"}"#.into()))
            .await
            .unwrap();
        let pong = ws.next().await.unwrap().unwrap();
        assert_eq!(pong.to_text().unwrap(), r#"{"channel":"pong"}"#);

        ws.send(Message::Text(r#"{"type":"allMids"}"#.into()))
            .await
            .unwrap();
        let echoed = ws.next().await.unwrap().unwrap();
        let echoed_json: Value = serde_json::from_str(echoed.to_text().unwrap()).unwrap();
        assert_eq!(echoed_json["channel"], "echo");
        assert_eq!(echoed_json["data"]["type"], "allMids");

        let _ = ws.close(None).await;
        shutdown.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn rpc_proxy_enforces_host_origin_content_type_filesnapshot_and_url_redaction() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();

        let state = Arc::new(RpcServerState {
            echo: true,
            pretty: false,
            is_testnet: true,
            api_url: "https://user:secretpass@private.rpc.example/hl?api_key=TOPSECRET".to_owned(),
            rpc_url: "https://token@explorer.example/rpc?key=SECRET2".to_owned(),
            ws_url: "wss://user:pw@ws.example/ws?auth=SECRET3".to_owned(),
            timeout_ms: Some(5000),
            http_transport: None,
            info_client: None,
        });

        let server_shutdown = shutdown.clone();
        let server_task = tokio::spawn(async move {
            let _ = serve_rpc_listener(listener, state, server_shutdown, false).await;
        });

        let client = reqwest::Client::new();

        // 1. /health redacts userinfo and query strings.
        let health_bytes = client
            .get(format!("http://{addr}/health"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let health: Value = serde_json::from_slice(&health_bytes).unwrap();
        let health_str = health.to_string();
        assert!(!health_str.contains("secretpass"));
        assert!(!health_str.contains("TOPSECRET"));
        assert!(!health_str.contains("SECRET2"));
        assert!(!health_str.contains("SECRET3"));
        assert_eq!(health["apiUrl"], "https://private.rpc.example/hl");
        assert_eq!(health["rpcUrl"], "https://explorer.example/rpc");
        assert_eq!(health["wsUrl"], "wss://ws.example/ws");

        // 2. DNS rebinding Host header is rejected with 403.
        let mut raw_stream = TcpStream::connect(addr).await.unwrap();
        raw_stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: evil.example:8787\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        raw_stream.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "got: {resp}");

        // 3. Cross-origin Origin header on HTTP /health is rejected with 403.
        let status = client
            .get(format!("http://{addr}/health"))
            .header("Origin", "https://evil.example")
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status.as_u16(), 403);

        // 4. Browser Origin header on WebSocket /ws upgrade (CSWSH) is rejected with 403.
        let mut ws_stream = TcpStream::connect(addr).await.unwrap();
        let ws_nonce = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"sample-ws-nonce!",
        );
        let ws_req = format!(
            "GET /ws HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {ws_nonce}\r\nSec-WebSocket-Version: 13\r\nOrigin: https://evil.example\r\n\r\n"
        );
        ws_stream.write_all(ws_req.as_bytes()).await.unwrap();
        let mut ws_resp = String::new();
        ws_stream.read_to_string(&mut ws_resp).await.unwrap();
        assert!(ws_resp.starts_with("HTTP/1.1 403 Forbidden"), "got: {ws_resp}");

        // 5. Simple text/plain POST CSRF on /info and /explorer is rejected with 415.
        let status = client
            .post(format!("http://{addr}/info"))
            .header("Content-Type", "text/plain")
            .body(r#"{"type":"allMids"}"#)
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status.as_u16(), 415);

        let status = client
            .post(format!("http://{addr}/explorer"))
            .header("Content-Type", "text/plain")
            .body(r#"{"type":"blockDetails","height":1}"#)
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status.as_u16(), 415);

        // 6. fileSnapshot RPC on POST /info is blocked with 403.
        let status = client
            .post(format!("http://{addr}/info"))
            .header("Content-Type", "application/json")
            .body(serde_json::to_vec(&json!({ "type": "fileSnapshot", "outPath": "/tmp/pwn" })).unwrap())
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status.as_u16(), 403);

        // 7. Duplicate Content-Length / Origin / Content-Type and non-chunked Transfer-Encoding return 400.
        for bad_req in [
            format!("POST /info HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 2\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"),
            format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nOrigin: http://{addr}\r\nConnection: close\r\n\r\n"),
            format!("POST /info HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"),
            format!("POST /info HTTP/1.1\r\nHost: {addr}\r\nTransfer-Encoding: gzip\r\nConnection: close\r\n\r\n"),
        ] {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(bad_req.as_bytes()).await.unwrap();
            let mut resp = String::new();
            s.read_to_string(&mut resp).await.unwrap();
            assert!(resp.starts_with("HTTP/1.1 400 Bad Request"), "got: {resp}");
        }

        // 8. WS client frame filter blocks fileSnapshot requests.
        assert!(is_blocked_ws_client_frame(
            r#"{"method":"post","id":1,"request":{"type":"info","payload":{"type":"fileSnapshot","outPath":"/tmp/pwn"}}}"#
        ));
        assert!(is_blocked_ws_client_frame(r#"{"type":"fileSnapshot"}"#));
        assert!(!is_blocked_ws_client_frame(r#"{"method":"ping"}"#));

        shutdown.cancel();
        let _ = server_task.await;
    }
}
