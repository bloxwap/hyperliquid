//! Typed client for the Hyperliquid Info API endpoint (all 91 methods).
//!
//! Mirrors `packages/hyperliquid/src/api/info/client.ts` 1:1, including:
//! - All 81 standard Info methods (with default and `*_with_options` variants for
//!   `CancellationToken` and `skip_validation`).
//! - All 10 pagination methods (5 `*_all` / `*_pages` pairs).

use crate::api::info::pagination::{collect_pages, fetch_pages, PageStream};
use crate::api::info::types::*;
use crate::errors::{HyperliquidError, Result};
use crate::transport::base::{Endpoint, RequestTransport, TransportResponse};
use crate::types::{is_lower_hex, normalize_address, normalize_cloid, OidOrCloid};
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};
use std::sync::Arc;

#[inline]
fn maybe_normalize_address(value: String, skip_validation: bool) -> Result<String> {
    if skip_validation || is_lower_hex(&value, Some(42)) {
        return Ok(value);
    }
    normalize_address(&value)
}

#[inline]
fn maybe_normalize_cloid(value: String, skip_validation: bool) -> Result<String> {
    if skip_validation || is_lower_hex(&value, Some(34)) {
        return Ok(value);
    }
    normalize_cloid(&value)
}

#[inline]
fn maybe_normalize_oid(value: OidOrCloid, skip_validation: bool) -> Result<OidOrCloid> {
    match value {
        OidOrCloid::Oid(n) => Ok(OidOrCloid::Oid(n)),
        OidOrCloid::Cloid(c) => Ok(OidOrCloid::Cloid(maybe_normalize_cloid(c, skip_validation)?)),
    }
}

#[inline]
fn payload_type_only(kind: &str) -> Value {
    let mut map = Map::with_capacity(1);
    map.insert("type".to_owned(), Value::String(kind.to_owned()));
    Value::Object(map)
}

#[inline]
fn payload_type_dex(kind: &str, dex: Option<String>) -> Value {
    let mut map = Map::with_capacity(if dex.is_some() { 2 } else { 1 });
    map.insert("type".to_owned(), Value::String(kind.to_owned()));
    if let Some(d) = dex {
        map.insert("dex".to_owned(), Value::String(d));
    }
    Value::Object(map)
}

#[inline]
fn payload_type_user(kind: &str, user: String, skip_validation: bool) -> Result<Value> {
    let user = maybe_normalize_address(user, skip_validation)?;
    let mut map = Map::with_capacity(2);
    map.insert("type".to_owned(), Value::String(kind.to_owned()));
    map.insert("user".to_owned(), Value::String(user));
    Ok(Value::Object(map))
}

#[inline]
fn payload_type_user_dex(
    kind: &str,
    user: String,
    dex: Option<String>,
    skip_validation: bool,
) -> Result<Value> {
    let user = maybe_normalize_address(user, skip_validation)?;
    let mut map = Map::with_capacity(if dex.is_some() { 3 } else { 2 });
    map.insert("type".to_owned(), Value::String(kind.to_owned()));
    map.insert("user".to_owned(), Value::String(user));
    if let Some(d) = dex {
        map.insert("dex".to_owned(), Value::String(d));
    }
    Ok(Value::Object(map))
}

/// Read-only client for the Hyperliquid Info API endpoint (`POST /info` or WS `post`).
#[derive(Clone)]
pub struct InfoClient {
    transport: Arc<dyn RequestTransport>,
}

impl InfoClient {
    /// Create a new `InfoClient` backed by `transport` (`HttpTransport` or `WebSocketTransport`).
    #[inline]
    pub fn new(transport: Arc<dyn RequestTransport>) -> Self {
        Self { transport }
    }

    /// Access the underlying request transport.
    #[inline]
    pub fn transport(&self) -> &Arc<dyn RequestTransport> {
        &self.transport
    }

    /// Execute a raw JSON request against `Endpoint::Info`.
    #[inline]
    pub async fn request_raw(
        &self,
        payload: &Value,
        opts: Option<InfoRequestOptions>,
    ) -> Result<Value> {
        let cancel = opts.and_then(|o| o.cancel);
        self.transport.request(Endpoint::Info, payload, cancel).await
    }

    #[inline]
    async fn post<R: DeserializeOwned>(
        &self,
        payload: &Value,
        opts: InfoRequestOptions,
    ) -> Result<R> {
        match self
            .transport
            .request_response(Endpoint::Info, payload, opts.cancel)
            .await?
        {
            TransportResponse::Bytes(bytes) => Ok(serde_json::from_slice(&bytes)?),
            TransportResponse::Value(raw) => Ok(serde_json::from_value(raw)?),
        }
    }

    // ============================================================
    // 1. activeAssetData
    // ============================================================

    /// Request user active asset data.
    pub async fn active_asset_data(
        &self,
        params: ActiveAssetDataParams,
    ) -> Result<ActiveAssetDataResponse> {
        self.active_asset_data_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user active asset data with custom request options.
    pub async fn active_asset_data_with_options(
        &self,
        params: ActiveAssetDataParams,
        opts: InfoRequestOptions,
    ) -> Result<ActiveAssetDataResponse> {
        let user = maybe_normalize_address(params.user, opts.skip_validation)?;
        let payload = json!({
            "type": "activeAssetData",
            "coin": params.coin,
            "user": user,
        });
        self.post(&payload, opts).await
    }

    // ============================================================
    // 2. allBorrowLendReserveStates
    // ============================================================

    /// Request all borrow/lend reserve states.
    pub async fn all_borrow_lend_reserve_states(
        &self,
    ) -> Result<Vec<(u32, BorrowLendReserveStateResponse)>> {
        self.all_borrow_lend_reserve_states_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request all borrow/lend reserve states with custom request options.
    pub async fn all_borrow_lend_reserve_states_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<(u32, BorrowLendReserveStateResponse)>> {
        let payload = payload_type_only("allBorrowLendReserveStates");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 3. allMids
    // ============================================================

    /// Request mid prices for all coins.
    pub async fn all_mids(&self, params: Option<AllMidsParams>) -> Result<AllMidsResponse> {
        self.all_mids_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request mid prices for all coins with custom request options.
    pub async fn all_mids_with_options(
        &self,
        params: Option<AllMidsParams>,
        opts: InfoRequestOptions,
    ) -> Result<AllMidsResponse> {
        let payload = payload_type_dex("allMids", params.and_then(|p| p.dex));
        self.post(&payload, opts).await
    }

    // ============================================================
    // 4. allPerpMetas
    // ============================================================

    /// Request trading metadata for all perpetual DEXs.
    pub async fn all_perp_metas(&self) -> Result<Vec<MetaResponse>> {
        self.all_perp_metas_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request trading metadata for all perpetual DEXs with custom request options.
    pub async fn all_perp_metas_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<MetaResponse>> {
        let payload = payload_type_only("allPerpMetas");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 5. approvedBuilders
    // ============================================================

    /// Request approved builders for a user.
    pub async fn approved_builders(
        &self,
        params: impl Into<ApprovedBuildersParams>,
    ) -> Result<Vec<String>> {
        self.approved_builders_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request approved builders for a user with custom request options.
    pub async fn approved_builders_with_options(
        &self,
        params: impl Into<ApprovedBuildersParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<String>> {
        let payload = payload_type_user("approvedBuilders", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 6. borrowLendReserveState
    // ============================================================

    /// Request borrow/lend reserve state for a token index.
    pub async fn borrow_lend_reserve_state(
        &self,
        params: impl Into<BorrowLendReserveStateParams>,
    ) -> Result<BorrowLendReserveStateResponse> {
        self.borrow_lend_reserve_state_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request borrow/lend reserve state with custom request options.
    pub async fn borrow_lend_reserve_state_with_options(
        &self,
        params: impl Into<BorrowLendReserveStateParams>,
        opts: InfoRequestOptions,
    ) -> Result<BorrowLendReserveStateResponse> {
        let params = params.into();
        let payload = json!({
            "type": "borrowLendReserveState",
            "token": params.token,
        });
        self.post(&payload, opts).await
    }

    // ============================================================
    // 7. borrowLendUserState
    // ============================================================

    /// Request borrow/lend state for a user.
    pub async fn borrow_lend_user_state(
        &self,
        params: impl Into<BorrowLendUserStateParams>,
    ) -> Result<BorrowLendUserStateResponse> {
        self.borrow_lend_user_state_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request borrow/lend state for a user with custom request options.
    pub async fn borrow_lend_user_state_with_options(
        &self,
        params: impl Into<BorrowLendUserStateParams>,
        opts: InfoRequestOptions,
    ) -> Result<BorrowLendUserStateResponse> {
        let payload =
            payload_type_user("borrowLendUserState", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 8. candleSnapshot (+ 9. candleSnapshotAll, 10. candleSnapshotPages)
    // ============================================================

    /// Request candlestick snapshots (wire format wraps parameters inside `req: { ... }`).
    pub async fn candle_snapshot(&self, params: CandleSnapshotParams) -> Result<Vec<Candle>> {
        self.candle_snapshot_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request candlestick snapshots with custom request options.
    pub async fn candle_snapshot_with_options(
        &self,
        params: CandleSnapshotParams,
        opts: InfoRequestOptions,
    ) -> Result<Vec<Candle>> {
        let mut req = Map::with_capacity(if params.end_time.is_some() { 4 } else { 3 });
        req.insert("coin".to_owned(), Value::String(params.coin));
        req.insert(
            "interval".to_owned(),
            Value::String(params.interval.as_str().to_owned()),
        );
        req.insert("startTime".to_owned(), json!(params.start_time));
        if let Some(end_time) = params.end_time {
            req.insert("endTime".to_owned(), json!(end_time));
        }
        let mut payload = Map::with_capacity(2);
        payload.insert("type".to_owned(), Value::String("candleSnapshot".to_owned()));
        payload.insert("req".to_owned(), Value::Object(req));
        self.post(&Value::Object(payload), opts).await
    }

    /// Request candlestick snapshots over a time range, automatically paginating (`page_limit = 5000`).
    pub async fn candle_snapshot_all(
        &self,
        params: CandleSnapshotParams,
        pagination: Option<PaginationOptions>,
        opts: Option<InfoRequestOptions>,
    ) -> Result<Vec<Candle>> {
        collect_pages(self.candle_snapshot_pages(params, pagination, opts)).await
    }

    /// Stream candlestick snapshots page by page (`page_limit = 5000`).
    pub fn candle_snapshot_pages(
        &self,
        params: CandleSnapshotParams,
        pagination: Option<PaginationOptions>,
        opts: Option<InfoRequestOptions>,
    ) -> PageStream<Candle> {
        let client = self.clone();
        let start_time = params.start_time;
        let opts = opts.unwrap_or_default();
        fetch_pages(
            move |next_start| {
                let client = client.clone();
                let mut page_params = params.clone();
                page_params.start_time = next_start;
                let opts = opts.clone();
                async move { client.candle_snapshot_with_options(page_params, opts).await }
            },
            start_time,
            5000,
            |candle: &Candle| candle.open_time,
            |candle: &Candle| candle.open_time.to_string(),
            pagination,
        )
    }

    // ============================================================
    // 11. clearinghouseState
    // ============================================================

    /// Request perpetuals clearinghouse state for a user.
    pub async fn clearinghouse_state(
        &self,
        params: impl Into<ClearinghouseStateParams>,
    ) -> Result<ClearinghouseStateResponse> {
        self.clearinghouse_state_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request perpetuals clearinghouse state for a user with custom request options.
    pub async fn clearinghouse_state_with_options(
        &self,
        params: impl Into<ClearinghouseStateParams>,
        opts: InfoRequestOptions,
    ) -> Result<ClearinghouseStateResponse> {
        let params = params.into();
        let payload = payload_type_user_dex(
            "clearinghouseState",
            params.user,
            params.dex,
            opts.skip_validation,
        )?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 12. delegations
    // ============================================================

    /// Request user staking delegations.
    pub async fn delegations(&self, params: impl Into<DelegationsParams>) -> Result<Vec<Delegation>> {
        self.delegations_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user staking delegations with custom request options.
    pub async fn delegations_with_options(
        &self,
        params: impl Into<DelegationsParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<Delegation>> {
        let payload = payload_type_user("delegations", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 13. delegatorHistory
    // ============================================================

    /// Request user staking history.
    pub async fn delegator_history(
        &self,
        params: impl Into<DelegatorHistoryParams>,
    ) -> Result<Vec<DelegatorHistoryItem>> {
        self.delegator_history_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user staking history with custom request options.
    pub async fn delegator_history_with_options(
        &self,
        params: impl Into<DelegatorHistoryParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<DelegatorHistoryItem>> {
        let payload =
            payload_type_user("delegatorHistory", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 14. delegatorRewards
    // ============================================================

    /// Request user staking rewards.
    pub async fn delegator_rewards(
        &self,
        params: impl Into<DelegatorRewardsParams>,
    ) -> Result<Vec<DelegatorReward>> {
        self.delegator_rewards_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user staking rewards with custom request options.
    pub async fn delegator_rewards_with_options(
        &self,
        params: impl Into<DelegatorRewardsParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<DelegatorReward>> {
        let payload =
            payload_type_user("delegatorRewards", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 15. delegatorSummary
    // ============================================================

    /// Request user staking summary.
    pub async fn delegator_summary(
        &self,
        params: impl Into<DelegatorSummaryParams>,
    ) -> Result<DelegatorSummary> {
        self.delegator_summary_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user staking summary with custom request options.
    pub async fn delegator_summary_with_options(
        &self,
        params: impl Into<DelegatorSummaryParams>,
        opts: InfoRequestOptions,
    ) -> Result<DelegatorSummary> {
        let payload =
            payload_type_user("delegatorSummary", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 16. exchangeStatus
    // ============================================================

    /// Request exchange system status information.
    pub async fn exchange_status(&self) -> Result<ExchangeStatusResponse> {
        self.exchange_status_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request exchange system status information with custom request options.
    pub async fn exchange_status_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<ExchangeStatusResponse> {
        let payload = payload_type_only("exchangeStatus");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 17. extraAgents
    // ============================================================

    /// Request user extra agents.
    pub async fn extra_agents(&self, params: impl Into<ExtraAgentsParams>) -> Result<Vec<ExtraAgent>> {
        self.extra_agents_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user extra agents with custom request options.
    pub async fn extra_agents_with_options(
        &self,
        params: impl Into<ExtraAgentsParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<ExtraAgent>> {
        let payload = payload_type_user("extraAgents", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 18. frontendOpenOrders
    // ============================================================

    /// Request frontend open orders (includes trigger / TP-SL / child order details).
    pub async fn frontend_open_orders(
        &self,
        params: impl Into<FrontendOpenOrdersParams>,
    ) -> Result<Vec<FrontendOpenOrder>> {
        self.frontend_open_orders_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request frontend open orders with custom request options.
    pub async fn frontend_open_orders_with_options(
        &self,
        params: impl Into<FrontendOpenOrdersParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<FrontendOpenOrder>> {
        let params = params.into();
        let payload = payload_type_user_dex(
            "frontendOpenOrders",
            params.user,
            params.dex,
            opts.skip_validation,
        )?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 19. fundingHistory (+ 20. fundingHistoryAll, 21. fundingHistoryPages)
    // ============================================================

    /// Request historical funding rates for a coin.
    pub async fn funding_history(
        &self,
        params: FundingHistoryParams,
    ) -> Result<Vec<FundingHistoryItem>> {
        self.funding_history_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request historical funding rates with custom request options.
    pub async fn funding_history_with_options(
        &self,
        params: FundingHistoryParams,
        opts: InfoRequestOptions,
    ) -> Result<Vec<FundingHistoryItem>> {
        let mut map = Map::with_capacity(if params.end_time.is_some() { 4 } else { 3 });
        map.insert("type".to_owned(), Value::String("fundingHistory".to_owned()));
        map.insert("coin".to_owned(), Value::String(params.coin));
        map.insert("startTime".to_owned(), json!(params.start_time));
        if let Some(end_time) = params.end_time {
            map.insert("endTime".to_owned(), json!(end_time));
        }
        self.post(&Value::Object(map), opts).await
    }

    /// Request historical funding rates over a time range, automatically paginating (`page_limit = 500`).
    pub async fn funding_history_all(
        &self,
        params: FundingHistoryParams,
        pagination: Option<PaginationOptions>,
        opts: Option<InfoRequestOptions>,
    ) -> Result<Vec<FundingHistoryItem>> {
        collect_pages(self.funding_history_pages(params, pagination, opts)).await
    }

    /// Stream historical funding rates page by page (`page_limit = 500`).
    pub fn funding_history_pages(
        &self,
        params: FundingHistoryParams,
        pagination: Option<PaginationOptions>,
        opts: Option<InfoRequestOptions>,
    ) -> PageStream<FundingHistoryItem> {
        let client = self.clone();
        let start_time = params.start_time;
        let opts = opts.unwrap_or_default();
        fetch_pages(
            move |next_start| {
                let client = client.clone();
                let mut page_params = params.clone();
                page_params.start_time = next_start;
                let opts = opts.clone();
                async move { client.funding_history_with_options(page_params, opts).await }
            },
            start_time,
            500,
            |record: &FundingHistoryItem| record.time,
            |record: &FundingHistoryItem| record.time.to_string(),
            pagination,
        )
    }

    // ============================================================
    // 22. gossipPriorityAuctionStatus
    // ============================================================

    /// Request gossip priority auction status.
    pub async fn gossip_priority_auction_status(
        &self,
    ) -> Result<GossipPriorityAuctionStatusResponse> {
        self.gossip_priority_auction_status_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request gossip priority auction status with custom request options.
    pub async fn gossip_priority_auction_status_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<GossipPriorityAuctionStatusResponse> {
        let payload = payload_type_only("gossipPriorityAuctionStatus");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 23. gossipRootIps
    // ============================================================

    /// Request gossip root IP addresses.
    pub async fn gossip_root_ips(&self) -> Result<Vec<String>> {
        self.gossip_root_ips_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request gossip root IP addresses with custom request options.
    pub async fn gossip_root_ips_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<String>> {
        let payload = payload_type_only("gossipRootIps");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 24. historicalOrders
    // ============================================================

    /// Request user historical orders (up to 2000 most recent).
    pub async fn historical_orders(
        &self,
        params: impl Into<HistoricalOrdersParams>,
    ) -> Result<Vec<HistoricalOrder>> {
        self.historical_orders_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user historical orders with custom request options.
    pub async fn historical_orders_with_options(
        &self,
        params: impl Into<HistoricalOrdersParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<HistoricalOrder>> {
        let payload =
            payload_type_user("historicalOrders", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 25. isVip
    // ============================================================

    /// Request whether a user has VIP status.
    pub async fn is_vip(&self, params: impl Into<IsVipParams>) -> Result<Option<bool>> {
        self.is_vip_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request whether a user has VIP status with custom request options.
    pub async fn is_vip_with_options(
        &self,
        params: impl Into<IsVipParams>,
        opts: InfoRequestOptions,
    ) -> Result<Option<bool>> {
        let payload = payload_type_user("isVip", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 26. l2Book
    // ============================================================

    /// Request L2 order book snapshot for a coin.
    pub async fn l2_book(&self, params: impl Into<L2BookParams>) -> Result<Option<L2BookResponse>> {
        self.l2_book_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request L2 order book snapshot with custom request options.
    pub async fn l2_book_with_options(
        &self,
        params: impl Into<L2BookParams>,
        opts: InfoRequestOptions,
    ) -> Result<Option<L2BookResponse>> {
        let params = params.into();
        if !opts.skip_validation {
            if let Some(n) = params.n_sig_figs {
                if !matches!(n, 2..=5) {
                    return Err(HyperliquidError::validation(format!(
                        "Invalid nSigFigs {n}: expected one of 2, 3, 4, 5"
                    )));
                }
            }
            if let Some(m) = params.mantissa {
                if !matches!(m, 2 | 5) {
                    return Err(HyperliquidError::validation(format!(
                        "Invalid mantissa {m}: expected 2 or 5"
                    )));
                }
            }
        }
        let mut map = Map::with_capacity(4);
        map.insert("type".to_owned(), Value::String("l2Book".to_owned()));
        map.insert("coin".to_owned(), Value::String(params.coin));
        if let Some(n) = params.n_sig_figs {
            map.insert("nSigFigs".to_owned(), json!(n));
        }
        if let Some(m) = params.mantissa {
            map.insert("mantissa".to_owned(), json!(m));
        }
        self.post(&Value::Object(map), opts).await
    }

    // ============================================================
    // 27. leadingVaults
    // ============================================================

    /// Request vaults led by a user.
    pub async fn leading_vaults(
        &self,
        params: impl Into<LeadingVaultsParams>,
    ) -> Result<Vec<LeadingVault>> {
        self.leading_vaults_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request vaults led by a user with custom request options.
    pub async fn leading_vaults_with_options(
        &self,
        params: impl Into<LeadingVaultsParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<LeadingVault>> {
        let payload = payload_type_user("leadingVaults", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 28. legalCheck
    // ============================================================

    /// Request legal verification status for a user.
    pub async fn legal_check(
        &self,
        params: impl Into<LegalCheckParams>,
    ) -> Result<LegalCheckResponse> {
        self.legal_check_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request legal verification status with custom request options.
    pub async fn legal_check_with_options(
        &self,
        params: impl Into<LegalCheckParams>,
        opts: InfoRequestOptions,
    ) -> Result<LegalCheckResponse> {
        let payload = payload_type_user("legalCheck", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 29. liquidatable
    // ============================================================

    /// Request currently liquidatable positions.
    pub async fn liquidatable(&self) -> Result<Vec<LiquidatablePosition>> {
        self.liquidatable_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request currently liquidatable positions with custom request options.
    pub async fn liquidatable_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<LiquidatablePosition>> {
        let payload = payload_type_only("liquidatable");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 30. marginTable
    // ============================================================

    /// Request a margin table by ID (and optional DEX).
    pub async fn margin_table(
        &self,
        params: impl Into<MarginTableParams>,
    ) -> Result<MarginTableResponse> {
        self.margin_table_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request a margin table with custom request options.
    pub async fn margin_table_with_options(
        &self,
        params: impl Into<MarginTableParams>,
        opts: InfoRequestOptions,
    ) -> Result<MarginTableResponse> {
        let params = params.into();
        let mut map = Map::with_capacity(if params.dex.is_some() { 3 } else { 2 });
        map.insert("type".to_owned(), Value::String("marginTable".to_owned()));
        map.insert("id".to_owned(), json!(params.id));
        if let Some(dex) = params.dex {
            map.insert("dex".to_owned(), Value::String(dex));
        }
        self.post(&Value::Object(map), opts).await
    }

    // ============================================================
    // 31. maxBuilderFee
    // ============================================================

    /// Request maximum approved builder fee (in tenths of a basis point).
    pub async fn max_builder_fee(&self, params: MaxBuilderFeeParams) -> Result<u64> {
        self.max_builder_fee_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request maximum approved builder fee with custom request options.
    pub async fn max_builder_fee_with_options(
        &self,
        params: MaxBuilderFeeParams,
        opts: InfoRequestOptions,
    ) -> Result<u64> {
        let user = maybe_normalize_address(params.user, opts.skip_validation)?;
        let builder = maybe_normalize_address(params.builder, opts.skip_validation)?;
        let payload = json!({
            "type": "maxBuilderFee",
            "user": user,
            "builder": builder,
        });
        self.post(&payload, opts).await
    }

    // ============================================================
    // 32. maxMarketOrderNtls
    // ============================================================

    /// Request maximum market order notionals by leverage tier.
    pub async fn max_market_order_ntls(&self) -> Result<Vec<(u32, String)>> {
        self.max_market_order_ntls_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request maximum market order notionals with custom request options.
    pub async fn max_market_order_ntls_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<(u32, String)>> {
        let payload = payload_type_only("maxMarketOrderNtls");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 33. meta
    // ============================================================

    /// Request perpetuals trading metadata (universe and margin tables).
    pub async fn meta(&self, params: Option<MetaParams>) -> Result<MetaResponse> {
        self.meta_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request perpetuals trading metadata with custom request options.
    pub async fn meta_with_options(
        &self,
        params: Option<MetaParams>,
        opts: InfoRequestOptions,
    ) -> Result<MetaResponse> {
        let payload = payload_type_dex("meta", params.and_then(|p| p.dex));
        self.post(&payload, opts).await
    }

    // ============================================================
    // 34. metaAndAssetCtxs
    // ============================================================

    /// Request perpetuals metadata together with live asset contexts.
    pub async fn meta_and_asset_ctxs(
        &self,
        params: Option<MetaAndAssetCtxsParams>,
    ) -> Result<(MetaResponse, Vec<PerpAssetCtx>)> {
        self.meta_and_asset_ctxs_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request perpetuals metadata and asset contexts with custom request options.
    pub async fn meta_and_asset_ctxs_with_options(
        &self,
        params: Option<MetaAndAssetCtxsParams>,
        opts: InfoRequestOptions,
    ) -> Result<(MetaResponse, Vec<PerpAssetCtx>)> {
        let payload = payload_type_dex("metaAndAssetCtxs", params.and_then(|p| p.dex));
        self.post(&payload, opts).await
    }

    // ============================================================
    // 35. openOrders
    // ============================================================

    /// Request open orders for a user.
    pub async fn open_orders(
        &self,
        params: impl Into<OpenOrdersParams>,
    ) -> Result<Vec<OpenOrder>> {
        self.open_orders_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request open orders for a user with custom request options.
    pub async fn open_orders_with_options(
        &self,
        params: impl Into<OpenOrdersParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<OpenOrder>> {
        let params = params.into();
        let payload =
            payload_type_user_dex("openOrders", params.user, params.dex, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 36. orderStatus
    // ============================================================

    /// Request status of an order by numeric OID or 34-char CLOID.
    pub async fn order_status(&self, params: OrderStatusParams) -> Result<OrderStatusResponse> {
        self.order_status_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request status of an order with custom request options.
    pub async fn order_status_with_options(
        &self,
        params: OrderStatusParams,
        opts: InfoRequestOptions,
    ) -> Result<OrderStatusResponse> {
        let user = maybe_normalize_address(params.user, opts.skip_validation)?;
        let oid = maybe_normalize_oid(params.oid, opts.skip_validation)?;
        let payload = json!({
            "type": "orderStatus",
            "user": user,
            "oid": oid,
        });
        self.post(&payload, opts).await
    }

    // ============================================================
    // 37. outcomeDeployerLimits
    // ============================================================

    /// Request remaining outcome deployer limits for a venue.
    pub async fn outcome_deployer_limits(
        &self,
        params: impl Into<OutcomeDeployerLimitsParams>,
    ) -> Result<OutcomeDeployerLimitsResponse> {
        self.outcome_deployer_limits_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request remaining outcome deployer limits with custom request options.
    pub async fn outcome_deployer_limits_with_options(
        &self,
        params: impl Into<OutcomeDeployerLimitsParams>,
        opts: InfoRequestOptions,
    ) -> Result<OutcomeDeployerLimitsResponse> {
        let params = params.into();
        if !opts.skip_validation && params.venue.is_empty() {
            return Err(HyperliquidError::validation(
                "outcomeDeployerLimits: venue must not be empty",
            ));
        }
        let payload = json!({
            "type": "outcomeDeployerLimits",
            "venue": params.venue,
        });
        self.post(&payload, opts).await
    }

    // ============================================================
    // 38. outcomeMeta
    // ============================================================

    /// Request outcome markets metadata.
    pub async fn outcome_meta(&self) -> Result<OutcomeMetaResponse> {
        self.outcome_meta_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request outcome markets metadata with custom request options.
    pub async fn outcome_meta_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<OutcomeMetaResponse> {
        let payload = payload_type_only("outcomeMeta");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 39. outcomeTemplates
    // ============================================================

    /// Request outcome templates.
    pub async fn outcome_templates(&self) -> Result<Vec<OutcomeTemplate>> {
        self.outcome_templates_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request outcome templates with custom request options.
    pub async fn outcome_templates_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<OutcomeTemplate>> {
        let payload = payload_type_only("outcomeTemplates");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 40. perpAnnotation
    // ============================================================

    /// Request perp market annotation for a coin.
    pub async fn perp_annotation(
        &self,
        params: impl Into<PerpAnnotationParams>,
    ) -> Result<Option<PerpAnnotation>> {
        self.perp_annotation_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request perp market annotation with custom request options.
    pub async fn perp_annotation_with_options(
        &self,
        params: impl Into<PerpAnnotationParams>,
        opts: InfoRequestOptions,
    ) -> Result<Option<PerpAnnotation>> {
        let payload = json!({
            "type": "perpAnnotation",
            "coin": params.into().coin,
        });
        self.post(&payload, opts).await
    }

    // ============================================================
    // 41. perpCategories
    // ============================================================

    /// Request perpetual market categories (`(coin, category)` tuples).
    pub async fn perp_categories(&self) -> Result<Vec<(String, String)>> {
        self.perp_categories_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request perpetual market categories with custom request options.
    pub async fn perp_categories_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<(String, String)>> {
        let payload = payload_type_only("perpCategories");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 42. perpConciseAnnotations
    // ============================================================

    /// Request concise annotations for all perpetual markets.
    pub async fn perp_concise_annotations(&self) -> Result<Vec<(String, PerpConciseAnnotation)>> {
        self.perp_concise_annotations_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request concise annotations with custom request options.
    pub async fn perp_concise_annotations_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<(String, PerpConciseAnnotation)>> {
        let payload = payload_type_only("perpConciseAnnotations");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 43. perpDeployAuctionStatus
    // ============================================================

    /// Request perpetual deployment gas auction status.
    pub async fn perp_deploy_auction_status(&self) -> Result<PerpDeployAuctionStatusResponse> {
        self.perp_deploy_auction_status_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request perpetual deployment gas auction status with custom request options.
    pub async fn perp_deploy_auction_status_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<PerpDeployAuctionStatusResponse> {
        let payload = payload_type_only("perpDeployAuctionStatus");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 44. perpDexLimits
    // ============================================================

    /// Request builder-deployed perpetual DEX limits.
    pub async fn perp_dex_limits(
        &self,
        params: impl Into<PerpDexLimitsParams>,
    ) -> Result<Option<PerpDexLimitsResponse>> {
        self.perp_dex_limits_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request builder-deployed perpetual DEX limits with custom request options.
    pub async fn perp_dex_limits_with_options(
        &self,
        params: impl Into<PerpDexLimitsParams>,
        opts: InfoRequestOptions,
    ) -> Result<Option<PerpDexLimitsResponse>> {
        let payload = json!({
            "type": "perpDexLimits",
            "dex": params.into().dex,
        });
        self.post(&payload, opts).await
    }

    // ============================================================
    // 45. perpDexs (+ 46. perpDexes alias)
    // ============================================================

    /// Request all perpetual DEXs (index 0 is `None` for the default Hyperliquid DEX).
    pub async fn perp_dexs(&self) -> Result<Vec<Option<PerpDex>>> {
        self.perp_dexs_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request all perpetual DEXs with custom request options.
    pub async fn perp_dexs_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<Option<PerpDex>>> {
        let payload = payload_type_only("perpDexs");
        self.post(&payload, opts).await
    }

    /// Alias for [`InfoClient::perp_dexs`].
    pub async fn perp_dexes(&self) -> Result<Vec<Option<PerpDex>>> {
        self.perp_dexs().await
    }

    /// Alias for [`InfoClient::perp_dexs_with_options`].
    pub async fn perp_dexes_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<Option<PerpDex>>> {
        self.perp_dexs_with_options(opts).await
    }

    // ============================================================
    // 47. perpDexStatus
    // ============================================================

    /// Request perpetual DEX status (net deposits).
    pub async fn perp_dex_status(
        &self,
        params: impl Into<PerpDexStatusParams>,
    ) -> Result<PerpDexStatusResponse> {
        self.perp_dex_status_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request perpetual DEX status with custom request options.
    pub async fn perp_dex_status_with_options(
        &self,
        params: impl Into<PerpDexStatusParams>,
        opts: InfoRequestOptions,
    ) -> Result<PerpDexStatusResponse> {
        let payload = json!({
            "type": "perpDexStatus",
            "dex": params.into().dex,
        });
        self.post(&payload, opts).await
    }

    // ============================================================
    // 48. perpsAtOpenInterestCap
    // ============================================================

    /// Request perpetuals currently at their open interest cap.
    pub async fn perps_at_open_interest_cap(
        &self,
        params: Option<PerpsAtOpenInterestCapParams>,
    ) -> Result<Vec<String>> {
        self.perps_at_open_interest_cap_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request perpetuals at open interest cap with custom request options.
    pub async fn perps_at_open_interest_cap_with_options(
        &self,
        params: Option<PerpsAtOpenInterestCapParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<String>> {
        let payload = payload_type_dex("perpsAtOpenInterestCap", params.and_then(|p| p.dex));
        self.post(&payload, opts).await
    }

    // ============================================================
    // 49. portfolio
    // ============================================================

    /// Request user portfolio performance history across time periods.
    pub async fn portfolio(
        &self,
        params: impl Into<PortfolioParams>,
    ) -> Result<PortfolioResponse> {
        self.portfolio_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user portfolio history with custom request options.
    pub async fn portfolio_with_options(
        &self,
        params: impl Into<PortfolioParams>,
        opts: InfoRequestOptions,
    ) -> Result<PortfolioResponse> {
        let payload = payload_type_user("portfolio", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 50. predictedFundings
    // ============================================================

    /// Request predicted funding rates across venues.
    pub async fn predicted_fundings(&self) -> Result<PredictedFundingsResponse> {
        self.predicted_fundings_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request predicted funding rates with custom request options.
    pub async fn predicted_fundings_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<PredictedFundingsResponse> {
        let payload = payload_type_only("predictedFundings");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 51. preTransferCheck
    // ============================================================

    /// Request pre-transfer validation checks for a destination `user` and `source`.
    pub async fn pre_transfer_check(
        &self,
        params: PreTransferCheckParams,
    ) -> Result<PreTransferCheckResponse> {
        self.pre_transfer_check_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request pre-transfer validation checks with custom request options.
    pub async fn pre_transfer_check_with_options(
        &self,
        params: PreTransferCheckParams,
        opts: InfoRequestOptions,
    ) -> Result<PreTransferCheckResponse> {
        let user = maybe_normalize_address(params.user, opts.skip_validation)?;
        let source = maybe_normalize_address(params.source, opts.skip_validation)?;
        let payload = json!({
            "type": "preTransferCheck",
            "user": user,
            "source": source,
        });
        self.post(&payload, opts).await
    }

    // ============================================================
    // 52. recentTrades
    // ============================================================

    /// Request recent public trades for a coin.
    pub async fn recent_trades(
        &self,
        params: impl Into<RecentTradesParams>,
    ) -> Result<Vec<RecentTrade>> {
        self.recent_trades_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request recent public trades with custom request options.
    pub async fn recent_trades_with_options(
        &self,
        params: impl Into<RecentTradesParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<RecentTrade>> {
        let payload = json!({
            "type": "recentTrades",
            "coin": params.into().coin,
        });
        self.post(&payload, opts).await
    }

    // ============================================================
    // 53. referral
    // ============================================================

    /// Request user referral status and reward history.
    pub async fn referral(&self, params: impl Into<ReferralParams>) -> Result<ReferralResponse> {
        self.referral_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user referral status with custom request options.
    pub async fn referral_with_options(
        &self,
        params: impl Into<ReferralParams>,
        opts: InfoRequestOptions,
    ) -> Result<ReferralResponse> {
        let payload = payload_type_user("referral", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 54. settledOutcome
    // ============================================================

    /// Request details of a settled outcome by outcome ID.
    pub async fn settled_outcome(
        &self,
        params: impl Into<SettledOutcomeParams>,
    ) -> Result<Option<SettledOutcomeResponse>> {
        self.settled_outcome_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request details of a settled outcome with custom request options.
    pub async fn settled_outcome_with_options(
        &self,
        params: impl Into<SettledOutcomeParams>,
        opts: InfoRequestOptions,
    ) -> Result<Option<SettledOutcomeResponse>> {
        let payload = json!({
            "type": "settledOutcome",
            "outcome": params.into().outcome,
        });
        self.post(&payload, opts).await
    }

    // ============================================================
    // 55. spotClearinghouseState
    // ============================================================

    /// Request spot clearinghouse balances for a user.
    pub async fn spot_clearinghouse_state(
        &self,
        params: impl Into<SpotClearinghouseStateParams>,
    ) -> Result<SpotClearinghouseStateResponse> {
        self.spot_clearinghouse_state_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request spot clearinghouse balances with custom request options.
    pub async fn spot_clearinghouse_state_with_options(
        &self,
        params: impl Into<SpotClearinghouseStateParams>,
        opts: InfoRequestOptions,
    ) -> Result<SpotClearinghouseStateResponse> {
        let payload = payload_type_user(
            "spotClearinghouseState",
            params.into().user,
            opts.skip_validation,
        )?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 56. spotDeployState
    // ============================================================

    /// Request spot deployment state for a user.
    pub async fn spot_deploy_state(
        &self,
        params: impl Into<SpotDeployStateParams>,
    ) -> Result<SpotDeployStateResponse> {
        self.spot_deploy_state_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request spot deployment state with custom request options.
    pub async fn spot_deploy_state_with_options(
        &self,
        params: impl Into<SpotDeployStateParams>,
        opts: InfoRequestOptions,
    ) -> Result<SpotDeployStateResponse> {
        let payload =
            payload_type_user("spotDeployState", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 57. spotMeta
    // ============================================================

    /// Request spot trading metadata (pairs and tokens).
    pub async fn spot_meta(&self) -> Result<SpotMetaResponse> {
        self.spot_meta_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request spot trading metadata with custom request options.
    pub async fn spot_meta_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<SpotMetaResponse> {
        let payload = payload_type_only("spotMeta");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 58. spotMetaAndAssetCtxs
    // ============================================================

    /// Request spot metadata together with live spot asset contexts.
    pub async fn spot_meta_and_asset_ctxs(&self) -> Result<(SpotMetaResponse, Vec<SpotAssetCtx>)> {
        self.spot_meta_and_asset_ctxs_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request spot metadata and asset contexts with custom request options.
    pub async fn spot_meta_and_asset_ctxs_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<(SpotMetaResponse, Vec<SpotAssetCtx>)> {
        let payload = payload_type_only("spotMetaAndAssetCtxs");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 59. spotPairDeployAuctionStatus
    // ============================================================

    /// Request spot pair deployment gas auction status.
    pub async fn spot_pair_deploy_auction_status(&self) -> Result<PerpDeployAuctionStatusResponse> {
        self.spot_pair_deploy_auction_status_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request spot pair deployment gas auction status with custom request options.
    pub async fn spot_pair_deploy_auction_status_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<PerpDeployAuctionStatusResponse> {
        let payload = payload_type_only("spotPairDeployAuctionStatus");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 60. subAccounts
    // ============================================================

    /// Request sub-accounts for a master user.
    pub async fn sub_accounts(
        &self,
        params: impl Into<SubAccountsParams>,
    ) -> Result<Option<Vec<SubAccount>>> {
        self.sub_accounts_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request sub-accounts with custom request options.
    pub async fn sub_accounts_with_options(
        &self,
        params: impl Into<SubAccountsParams>,
        opts: InfoRequestOptions,
    ) -> Result<Option<Vec<SubAccount>>> {
        let payload = payload_type_user("subAccounts", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 61. subAccounts2 (+ 62. subAccountsV2 alias)
    // ============================================================

    /// Request v2 sub-accounts (per-DEX clearinghouse states + abstraction mode).
    pub async fn sub_accounts2(
        &self,
        params: impl Into<SubAccounts2Params>,
    ) -> Result<Option<Vec<SubAccountV2>>> {
        self.sub_accounts2_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request v2 sub-accounts with custom request options.
    pub async fn sub_accounts2_with_options(
        &self,
        params: impl Into<SubAccounts2Params>,
        opts: InfoRequestOptions,
    ) -> Result<Option<Vec<SubAccountV2>>> {
        let payload = payload_type_user("subAccounts2", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    /// Alias for [`InfoClient::sub_accounts2`].
    pub async fn sub_accounts_v2(
        &self,
        params: impl Into<SubAccountsV2Params>,
    ) -> Result<Option<Vec<SubAccountV2>>> {
        self.sub_accounts2(params).await
    }

    /// Alias for [`InfoClient::sub_accounts2_with_options`].
    pub async fn sub_accounts_v2_with_options(
        &self,
        params: impl Into<SubAccountsV2Params>,
        opts: InfoRequestOptions,
    ) -> Result<Option<Vec<SubAccountV2>>> {
        self.sub_accounts2_with_options(params, opts).await
    }

    // ============================================================
    // 63. tokenDetails
    // ============================================================

    /// Request detailed spot token information by 34-char `tokenId`.
    pub async fn token_details(
        &self,
        params: impl Into<TokenDetailsParams>,
    ) -> Result<TokenDetailsResponse> {
        self.token_details_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request detailed spot token information with custom request options.
    pub async fn token_details_with_options(
        &self,
        params: impl Into<TokenDetailsParams>,
        opts: InfoRequestOptions,
    ) -> Result<TokenDetailsResponse> {
        let token_id = maybe_normalize_cloid(params.into().token_id, opts.skip_validation)?;
        let payload = json!({
            "type": "tokenDetails",
            "tokenId": token_id,
        });
        self.post(&payload, opts).await
    }

    // ============================================================
    // 64. twapHistory
    // ============================================================

    /// Request TWAP order history for a user.
    pub async fn twap_history(
        &self,
        params: impl Into<TwapHistoryParams>,
    ) -> Result<Vec<TwapHistoryItem>> {
        self.twap_history_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request TWAP order history with custom request options.
    pub async fn twap_history_with_options(
        &self,
        params: impl Into<TwapHistoryParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<TwapHistoryItem>> {
        let payload = payload_type_user("twapHistory", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 65. usdcRouting
    // ============================================================

    /// Request USDC deposit and withdrawal routing configuration.
    pub async fn usdc_routing(&self) -> Result<UsdcRoutingResponse> {
        self.usdc_routing_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request USDC deposit and withdrawal routing with custom request options.
    pub async fn usdc_routing_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<UsdcRoutingResponse> {
        let payload = payload_type_only("usdcRouting");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 66. userAbstraction
    // ============================================================

    /// Request account abstraction mode for a user.
    pub async fn user_abstraction(
        &self,
        params: impl Into<UserAbstractionParams>,
    ) -> Result<UserAbstractionResponse> {
        self.user_abstraction_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request account abstraction mode with custom request options.
    pub async fn user_abstraction_with_options(
        &self,
        params: impl Into<UserAbstractionParams>,
        opts: InfoRequestOptions,
    ) -> Result<UserAbstractionResponse> {
        let payload =
            payload_type_user("userAbstraction", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 67. userBorrowLendInterest
    // ============================================================

    /// Request user borrow/lend interest history over a time range.
    pub async fn user_borrow_lend_interest(
        &self,
        params: UserBorrowLendInterestParams,
    ) -> Result<Vec<UserBorrowLendInterestItem>> {
        self.user_borrow_lend_interest_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user borrow/lend interest history with custom request options.
    pub async fn user_borrow_lend_interest_with_options(
        &self,
        params: UserBorrowLendInterestParams,
        opts: InfoRequestOptions,
    ) -> Result<Vec<UserBorrowLendInterestItem>> {
        let user = maybe_normalize_address(params.user, opts.skip_validation)?;
        let mut map = Map::with_capacity(if params.end_time.is_some() { 4 } else { 3 });
        map.insert(
            "type".to_owned(),
            Value::String("userBorrowLendInterest".to_owned()),
        );
        map.insert("user".to_owned(), Value::String(user));
        map.insert("startTime".to_owned(), json!(params.start_time));
        if let Some(end_time) = params.end_time {
            map.insert("endTime".to_owned(), json!(end_time));
        }
        self.post(&Value::Object(map), opts).await
    }

    // ============================================================
    // 68. userDexAbstraction
    // ============================================================

    /// Request whether HIP-3 DEX abstraction is enabled for a user.
    pub async fn user_dex_abstraction(
        &self,
        params: impl Into<UserDexAbstractionParams>,
    ) -> Result<Option<bool>> {
        self.user_dex_abstraction_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request whether HIP-3 DEX abstraction is enabled with custom request options.
    pub async fn user_dex_abstraction_with_options(
        &self,
        params: impl Into<UserDexAbstractionParams>,
        opts: InfoRequestOptions,
    ) -> Result<Option<bool>> {
        let payload =
            payload_type_user("userDexAbstraction", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 69. userFees
    // ============================================================

    /// Request user fee schedule, rates, volumes, and discounts.
    pub async fn user_fees(&self, params: impl Into<UserFeesParams>) -> Result<UserFeesResponse> {
        self.user_fees_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user fee schedule with custom request options.
    pub async fn user_fees_with_options(
        &self,
        params: impl Into<UserFeesParams>,
        opts: InfoRequestOptions,
    ) -> Result<UserFeesResponse> {
        let payload = payload_type_user("userFees", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 70. userFills
    // ============================================================

    /// Request recent fills for a user (up to 2000).
    pub async fn user_fills(
        &self,
        params: impl Into<UserFillsParams>,
    ) -> Result<Vec<UserFillResponseItem>> {
        self.user_fills_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request recent fills for a user with custom request options.
    pub async fn user_fills_with_options(
        &self,
        params: impl Into<UserFillsParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<UserFillResponseItem>> {
        let params = params.into();
        let user = maybe_normalize_address(params.user, opts.skip_validation)?;
        let mut map = Map::with_capacity(3);
        map.insert("type".to_owned(), Value::String("userFills".to_owned()));
        map.insert("user".to_owned(), Value::String(user));
        if let Some(agg) = params.aggregate_by_time {
            map.insert("aggregateByTime".to_owned(), Value::Bool(agg));
        }
        self.post(&Value::Object(map), opts).await
    }

    // ============================================================
    // 71. userFillsByTime (+ 72. userFillsByTimeAll, 73. userFillsByTimePages)
    // ============================================================

    /// Request user fills filtered by time range.
    pub async fn user_fills_by_time(
        &self,
        params: UserFillsByTimeParams,
    ) -> Result<Vec<UserFillResponseItem>> {
        self.user_fills_by_time_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user fills filtered by time range with custom request options.
    pub async fn user_fills_by_time_with_options(
        &self,
        params: UserFillsByTimeParams,
        opts: InfoRequestOptions,
    ) -> Result<Vec<UserFillResponseItem>> {
        let user = maybe_normalize_address(params.user, opts.skip_validation)?;
        let mut map = Map::with_capacity(6);
        map.insert("type".to_owned(), Value::String("userFillsByTime".to_owned()));
        map.insert("user".to_owned(), Value::String(user));
        map.insert("startTime".to_owned(), json!(params.start_time));
        if let Some(end_time) = params.end_time {
            map.insert("endTime".to_owned(), json!(end_time));
        }
        if let Some(agg) = params.aggregate_by_time {
            map.insert("aggregateByTime".to_owned(), Value::Bool(agg));
        }
        if let Some(rev) = params.reversed {
            map.insert("reversed".to_owned(), Value::Bool(rev));
        }
        self.post(&Value::Object(map), opts).await
    }

    /// Request user fills over a time range, automatically paginating (`page_limit = 2000`).
    ///
    /// Rejects `params.reversed == Some(true)` with `HyperliquidError::Validation` before sending any request.
    pub async fn user_fills_by_time_all(
        &self,
        params: UserFillsByTimeParams,
        pagination: Option<PaginationOptions>,
        opts: Option<InfoRequestOptions>,
    ) -> Result<Vec<UserFillResponseItem>> {
        collect_pages(self.user_fills_by_time_pages(params, pagination, opts)).await
    }

    /// Stream user fills page by page (`page_limit = 2000`).
    ///
    /// Rejects `params.reversed == Some(true)` with `HyperliquidError::Validation` before sending any request.
    pub fn user_fills_by_time_pages(
        &self,
        params: UserFillsByTimeParams,
        pagination: Option<PaginationOptions>,
        opts: Option<InfoRequestOptions>,
    ) -> PageStream<UserFillResponseItem> {
        if params.reversed == Some(true) {
            return PageStream::from_err(HyperliquidError::validation(
                "`reversed: true` is not supported: pagination walks forward from `startTime` and needs ascending pages.",
            ));
        }
        let client = self.clone();
        let start_time = params.start_time;
        let opts = opts.unwrap_or_default();
        fetch_pages(
            move |next_start| {
                let client = client.clone();
                let mut page_params = params.clone();
                page_params.start_time = next_start;
                let opts = opts.clone();
                async move { client.user_fills_by_time_with_options(page_params, opts).await }
            },
            start_time,
            2000,
            |item: &UserFillResponseItem| item.fill.time,
            |item: &UserFillResponseItem| item.fill.tid.to_string(),
            pagination,
        )
    }

    // ============================================================
    // 74. userFunding
    // ============================================================

    /// Request funding payment history for a user.
    pub async fn user_funding(
        &self,
        params: impl Into<UserFundingParams>,
    ) -> Result<Vec<UserFundingItem>> {
        self.user_funding_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request funding payment history with custom request options.
    pub async fn user_funding_with_options(
        &self,
        params: impl Into<UserFundingParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<UserFundingItem>> {
        let params = params.into();
        let user = maybe_normalize_address(params.user, opts.skip_validation)?;
        let mut map = Map::with_capacity(4);
        map.insert("type".to_owned(), Value::String("userFunding".to_owned()));
        map.insert("user".to_owned(), Value::String(user));
        if let Some(start_time) = params.start_time {
            map.insert("startTime".to_owned(), json!(start_time));
        }
        if let Some(end_time) = params.end_time {
            map.insert("endTime".to_owned(), json!(end_time));
        }
        self.post(&Value::Object(map), opts).await
    }

    // ============================================================
    // 75. userNonFundingLedgerUpdates (+ 76. *All, 77. *Pages)
    // ============================================================

    /// Request non-funding ledger updates (deposits, withdrawals, transfers, liquidations, etc.).
    pub async fn user_non_funding_ledger_updates(
        &self,
        params: impl Into<UserNonFundingLedgerUpdatesParams>,
    ) -> Result<Vec<UserNonFundingLedgerUpdate>> {
        self.user_non_funding_ledger_updates_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request non-funding ledger updates with custom request options.
    pub async fn user_non_funding_ledger_updates_with_options(
        &self,
        params: impl Into<UserNonFundingLedgerUpdatesParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<UserNonFundingLedgerUpdate>> {
        let params = params.into();
        let user = maybe_normalize_address(params.user, opts.skip_validation)?;
        let mut map = Map::with_capacity(4);
        map.insert(
            "type".to_owned(),
            Value::String("userNonFundingLedgerUpdates".to_owned()),
        );
        map.insert("user".to_owned(), Value::String(user));
        if let Some(start_time) = params.start_time {
            map.insert("startTime".to_owned(), json!(start_time));
        }
        if let Some(end_time) = params.end_time {
            map.insert("endTime".to_owned(), json!(end_time));
        }
        self.post(&Value::Object(map), opts).await
    }

    /// Request non-funding ledger updates over a time range, automatically paginating (`page_limit = 500`).
    pub async fn user_non_funding_ledger_updates_all(
        &self,
        params: UserNonFundingLedgerUpdatesAllParams,
        pagination: Option<PaginationOptions>,
        opts: Option<InfoRequestOptions>,
    ) -> Result<Vec<UserNonFundingLedgerUpdate>> {
        collect_pages(self.user_non_funding_ledger_updates_pages(params, pagination, opts)).await
    }

    /// Stream non-funding ledger updates page by page (`page_limit = 500`).
    pub fn user_non_funding_ledger_updates_pages(
        &self,
        params: UserNonFundingLedgerUpdatesPagesParams,
        pagination: Option<PaginationOptions>,
        opts: Option<InfoRequestOptions>,
    ) -> PageStream<UserNonFundingLedgerUpdate> {
        let client = self.clone();
        let start_time = params.start_time;
        let opts = opts.unwrap_or_default();
        fetch_pages(
            move |next_start| {
                let client = client.clone();
                let page_params = UserNonFundingLedgerUpdatesParams {
                    user: params.user.clone(),
                    start_time: Some(next_start),
                    end_time: params.end_time,
                };
                let opts = opts.clone();
                async move {
                    client
                        .user_non_funding_ledger_updates_with_options(page_params, opts)
                        .await
                }
            },
            start_time,
            500,
            |u: &UserNonFundingLedgerUpdate| u.time,
            |u: &UserNonFundingLedgerUpdate| format!("{}:{}", u.hash, u.time),
            pagination,
        )
    }

    // ============================================================
    // 78. userRateLimit
    // ============================================================

    /// Request API rate limit usage and allowance for a user.
    pub async fn user_rate_limit(
        &self,
        params: impl Into<UserRateLimitParams>,
    ) -> Result<UserRateLimitResponse> {
        self.user_rate_limit_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request API rate limit usage with custom request options.
    pub async fn user_rate_limit_with_options(
        &self,
        params: impl Into<UserRateLimitParams>,
        opts: InfoRequestOptions,
    ) -> Result<UserRateLimitResponse> {
        let payload = payload_type_user("userRateLimit", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 79. userRole
    // ============================================================

    /// Request account role (`missing`, `user`, `vault`, `agent`, `subAccount`).
    pub async fn user_role(
        &self,
        params: impl Into<UserRoleParams>,
    ) -> Result<UserRoleResponse> {
        self.user_role_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request account role with custom request options.
    pub async fn user_role_with_options(
        &self,
        params: impl Into<UserRoleParams>,
        opts: InfoRequestOptions,
    ) -> Result<UserRoleResponse> {
        let payload = payload_type_user("userRole", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 80. userStarState
    // ============================================================

    /// Request HIP-3 star state for a user across DEXs (`None` for users restricted from trading HIP-3* assets).
    pub async fn user_star_state(
        &self,
        params: impl Into<UserStarStateParams>,
    ) -> Result<Option<UserStarStateResponse>> {
        self.user_star_state_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request HIP-3 star state with custom request options (`None` for users restricted from trading HIP-3* assets).
    pub async fn user_star_state_with_options(
        &self,
        params: impl Into<UserStarStateParams>,
        opts: InfoRequestOptions,
    ) -> Result<Option<UserStarStateResponse>> {
        let payload = payload_type_user("userStarState", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 81. userToMultiSigSigners
    // ============================================================

    /// Request multi-sig signers and threshold for a multi-sig user.
    pub async fn user_to_multi_sig_signers(
        &self,
        params: impl Into<UserToMultiSigSignersParams>,
    ) -> Result<Option<UserToMultiSigSignersResponse>> {
        self.user_to_multi_sig_signers_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request multi-sig signers with custom request options.
    pub async fn user_to_multi_sig_signers_with_options(
        &self,
        params: impl Into<UserToMultiSigSignersParams>,
        opts: InfoRequestOptions,
    ) -> Result<Option<UserToMultiSigSignersResponse>> {
        let payload = payload_type_user(
            "userToMultiSigSigners",
            params.into().user,
            opts.skip_validation,
        )?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 82. userTwapSliceFills
    // ============================================================

    /// Request recent TWAP slice fills for a user.
    pub async fn user_twap_slice_fills(
        &self,
        params: impl Into<UserTwapSliceFillsParams>,
    ) -> Result<Vec<UserTwapSliceFill>> {
        self.user_twap_slice_fills_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request recent TWAP slice fills with custom request options.
    pub async fn user_twap_slice_fills_with_options(
        &self,
        params: impl Into<UserTwapSliceFillsParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<UserTwapSliceFill>> {
        let payload = payload_type_user(
            "userTwapSliceFills",
            params.into().user,
            opts.skip_validation,
        )?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 83. userTwapSliceFillsByTime (+ 84. *All, 85. *Pages)
    // ============================================================

    /// Request user TWAP slice fills filtered by time range.
    pub async fn user_twap_slice_fills_by_time(
        &self,
        params: UserTwapSliceFillsByTimeParams,
    ) -> Result<Vec<UserTwapSliceFill>> {
        self.user_twap_slice_fills_by_time_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request user TWAP slice fills by time range with custom request options.
    pub async fn user_twap_slice_fills_by_time_with_options(
        &self,
        params: UserTwapSliceFillsByTimeParams,
        opts: InfoRequestOptions,
    ) -> Result<Vec<UserTwapSliceFill>> {
        let user = maybe_normalize_address(params.user, opts.skip_validation)?;
        let mut map = Map::with_capacity(if params.end_time.is_some() { 4 } else { 3 });
        map.insert(
            "type".to_owned(),
            Value::String("userTwapSliceFillsByTime".to_owned()),
        );
        map.insert("user".to_owned(), Value::String(user));
        map.insert("startTime".to_owned(), json!(params.start_time));
        if let Some(end_time) = params.end_time {
            map.insert("endTime".to_owned(), json!(end_time));
        }
        self.post(&Value::Object(map), opts).await
    }

    /// Request user TWAP slice fills over a time range, automatically paginating (`page_limit = 500`).
    pub async fn user_twap_slice_fills_by_time_all(
        &self,
        params: UserTwapSliceFillsByTimeParams,
        pagination: Option<PaginationOptions>,
        opts: Option<InfoRequestOptions>,
    ) -> Result<Vec<UserTwapSliceFill>> {
        collect_pages(self.user_twap_slice_fills_by_time_pages(params, pagination, opts)).await
    }

    /// Stream user TWAP slice fills page by page (`page_limit = 500`).
    pub fn user_twap_slice_fills_by_time_pages(
        &self,
        params: UserTwapSliceFillsByTimeParams,
        pagination: Option<PaginationOptions>,
        opts: Option<InfoRequestOptions>,
    ) -> PageStream<UserTwapSliceFill> {
        let client = self.clone();
        let start_time = params.start_time;
        let opts = opts.unwrap_or_default();
        fetch_pages(
            move |next_start| {
                let client = client.clone();
                let mut page_params = params.clone();
                page_params.start_time = next_start;
                let opts = opts.clone();
                async move {
                    client
                        .user_twap_slice_fills_by_time_with_options(page_params, opts)
                        .await
                }
            },
            start_time,
            500,
            |s: &UserTwapSliceFill| s.fill.time,
            |s: &UserTwapSliceFill| s.fill.tid.to_string(),
            pagination,
        )
    }

    // ============================================================
    // 86. userVaultEquities
    // ============================================================

    /// Request vault equity positions for a user.
    pub async fn user_vault_equities(
        &self,
        params: impl Into<UserVaultEquitiesParams>,
    ) -> Result<Vec<UserVaultEquity>> {
        self.user_vault_equities_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request vault equity positions with custom request options.
    pub async fn user_vault_equities_with_options(
        &self,
        params: impl Into<UserVaultEquitiesParams>,
        opts: InfoRequestOptions,
    ) -> Result<Vec<UserVaultEquity>> {
        let payload =
            payload_type_user("userVaultEquities", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }

    // ============================================================
    // 87. validatorL1Votes
    // ============================================================

    /// Request pending validator L1 governance votes.
    pub async fn validator_l1_votes(&self) -> Result<Vec<ValidatorL1Vote>> {
        self.validator_l1_votes_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request pending validator L1 governance votes with custom request options.
    pub async fn validator_l1_votes_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<ValidatorL1Vote>> {
        let payload = payload_type_only("validatorL1Votes");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 88. validatorSummaries
    // ============================================================

    /// Request validator performance summaries.
    pub async fn validator_summaries(&self) -> Result<Vec<ValidatorSummary>> {
        self.validator_summaries_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request validator performance summaries with custom request options.
    pub async fn validator_summaries_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<ValidatorSummary>> {
        let payload = payload_type_only("validatorSummaries");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 89. vaultDetails
    // ============================================================

    /// Request details of a vault (returns `None` if vault does not exist).
    pub async fn vault_details(
        &self,
        params: impl Into<VaultDetailsParams>,
    ) -> Result<Option<VaultDetailsResponse>> {
        self.vault_details_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request details of a vault with custom request options.
    pub async fn vault_details_with_options(
        &self,
        params: impl Into<VaultDetailsParams>,
        opts: InfoRequestOptions,
    ) -> Result<Option<VaultDetailsResponse>> {
        let params = params.into();
        let vault_address = maybe_normalize_address(params.vault_address, opts.skip_validation)?;
        let user = match params.user {
            Some(u) => Some(maybe_normalize_address(u, opts.skip_validation)?),
            None => None,
        };
        let mut map = Map::with_capacity(if user.is_some() { 3 } else { 2 });
        map.insert("type".to_owned(), Value::String("vaultDetails".to_owned()));
        map.insert("vaultAddress".to_owned(), Value::String(vault_address));
        if let Some(u) = user {
            map.insert("user".to_owned(), Value::String(u));
        }
        self.post(&Value::Object(map), opts).await
    }

    // ============================================================
    // 90. vaultSummaries
    // ============================================================

    /// Request summaries of all vaults.
    pub async fn vault_summaries(&self) -> Result<Vec<VaultSummary>> {
        self.vault_summaries_with_options(InfoRequestOptions::default())
            .await
    }

    /// Request summaries of all vaults with custom request options.
    pub async fn vault_summaries_with_options(
        &self,
        opts: InfoRequestOptions,
    ) -> Result<Vec<VaultSummary>> {
        let payload = payload_type_only("vaultSummaries");
        self.post(&payload, opts).await
    }

    // ============================================================
    // 91. webData2
    // ============================================================

    /// Request comprehensive user and market overview (`webData2`).
    pub async fn web_data2(&self, params: impl Into<WebData2Params>) -> Result<WebData2Response> {
        self.web_data2_with_options(params, InfoRequestOptions::default())
            .await
    }

    /// Request comprehensive user and market overview with custom request options.
    pub async fn web_data2_with_options(
        &self,
        params: impl Into<WebData2Params>,
        opts: InfoRequestOptions,
    ) -> Result<WebData2Response> {
        let payload = payload_type_user("webData2", params.into().user, opts.skip_validation)?;
        self.post(&payload, opts).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;
    use tokio_util::sync::CancellationToken;

    struct MockTransport {
        calls: Mutex<Vec<(Endpoint, Value, bool)>>,
        responder: Box<dyn Fn(&Value) -> Value + Send + Sync>,
    }

    impl MockTransport {
        fn new(f: impl Fn(&Value) -> Value + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                responder: Box::new(f),
            })
        }
    }

    #[async_trait]
    impl RequestTransport for MockTransport {
        fn is_testnet(&self) -> bool {
            false
        }

        async fn request(
            &self,
            endpoint: Endpoint,
            payload: &Value,
            cancel: Option<CancellationToken>,
        ) -> Result<Value> {
            self.calls
                .lock()
                .unwrap()
                .push((endpoint, payload.clone(), cancel.is_some()));
            Ok((self.responder)(payload))
        }
    }

    const USER: &str = "0x0000000000000000000000000000000000000001";
    const UPPER_USER: &str = "0xAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    #[tokio::test]
    async fn validation_normalizes_and_skip_validation_bypasses() {
        let transport = MockTransport::new(|_| json!({}));
        let client = InfoClient::new(transport.clone());

        // Invalid address fails before transport call
        let err = client.clearinghouse_state("not-an-address").await.unwrap_err();
        assert!(matches!(err, HyperliquidError::Validation(_)));
        assert!(transport.calls.lock().unwrap().is_empty());

        // Checksummed / uppercase address is lowercased on validated path
        let _ = client.clearinghouse_state(UPPER_USER).await.unwrap();
        // Skip validation sends verbatim
        let _ = client
            .clearinghouse_state_with_options(UPPER_USER, InfoRequestOptions::skip_validation())
            .await
            .unwrap();
        let _ = client
            .clearinghouse_state_with_options("not-an-address", InfoRequestOptions::skip_validation())
            .await
            .unwrap();

        let calls = transport.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].0, Endpoint::Info);
        assert_eq!(
            calls[0].1,
            json!({ "type": "clearinghouseState", "user": UPPER_USER.to_ascii_lowercase() })
        );
        assert_eq!(
            calls[1].1,
            json!({ "type": "clearinghouseState", "user": UPPER_USER })
        );
        assert_eq!(
            calls[2].1,
            json!({ "type": "clearinghouseState", "user": "not-an-address" })
        );
    }

    #[tokio::test]
    async fn candle_snapshot_wraps_params_in_req() {
        let transport = MockTransport::new(|_| {
            json!([
                {
                    "t": 1700000000000u64,
                    "T": 1700003599999u64,
                    "s": "BTC",
                    "i": "1h",
                    "o": "40000",
                    "c": "40500",
                    "h": "41000",
                    "l": "39900",
                    "v": "123.45",
                    "n": 500
                }
            ])
        });
        let client = InfoClient::new(transport.clone());
        let candles = client
            .candle_snapshot(CandleSnapshotParams {
                coin: "BTC".to_owned(),
                interval: CandleInterval::H1,
                start_time: 1700000000000,
                end_time: Some(1700003600000),
            })
            .await
            .unwrap();
        assert_eq!(candles.len(), 1);
        assert_eq!(candles[0].open_time, 1700000000000);
        assert_eq!(candles[0].close_time, 1700003599999);
        assert_eq!(candles[0].interval, CandleInterval::H1);

        let calls = transport.calls.lock().unwrap();
        assert_eq!(
            calls[0].1,
            json!({
                "type": "candleSnapshot",
                "req": {
                    "coin": "BTC",
                    "interval": "1h",
                    "startTime": 1700000000000u64,
                    "endTime": 1700003600000u64
                }
            })
        );
    }

    #[tokio::test]
    async fn user_fills_by_time_all_rejects_reversed_true_before_request() {
        let transport = MockTransport::new(|_| json!([]));
        let client = InfoClient::new(transport.clone());

        let err = client
            .user_fills_by_time_all(
                UserFillsByTimeParams {
                    user: USER.to_owned(),
                    start_time: 0,
                    end_time: None,
                    aggregate_by_time: None,
                    reversed: Some(true),
                },
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, HyperliquidError::Validation(_)));
        assert!(transport.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn l2_book_validates_sig_figs_and_mantissa() {
        let transport = MockTransport::new(|_| json!(null));
        let client = InfoClient::new(transport.clone());

        let err = client
            .l2_book(L2BookParams {
                coin: "BTC".to_owned(),
                n_sig_figs: Some(6),
                mantissa: None,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, HyperliquidError::Validation(_)));

        let err = client
            .l2_book(L2BookParams {
                coin: "BTC".to_owned(),
                n_sig_figs: Some(5),
                mantissa: Some(3),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, HyperliquidError::Validation(_)));
        assert!(transport.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn all_24_non_funding_ledger_delta_variants_deserialize() {
        let samples = vec![
            json!({"type": "accountClassTransfer", "usdc": "10", "toPerp": true}),
            json!({"type": "deposit", "usdc": "100"}),
            json!({"type": "internalTransfer", "usdc": "5", "user": USER, "destination": USER, "fee": "0"}),
            json!({"type": "liquidation", "liquidatedNtlPos": "100", "accountValue": "10", "leverageType": "Cross", "liquidatedPositions": [{"coin": "BTC", "szi": "0.1"}]}),
            json!({"type": "rewardsClaim", "amount": "1", "token": "USDC"}),
            json!({"type": "spotTransfer", "token": "PURR", "amount": "10", "usdcValue": "2", "user": USER, "destination": USER, "fee": "0", "nativeTokenFee": "0", "nonce": null, "feeToken": "USDC"}),
            json!({"type": "subAccountTransfer", "usdc": "50", "user": USER, "destination": USER}),
            json!({"type": "vaultCreate", "vault": USER, "usdc": "100", "fee": "0"}),
            json!({"type": "vaultDeposit", "vault": USER, "usdc": "100"}),
            json!({"type": "vaultDistribution", "vault": USER, "usdc": "10"}),
            json!({"type": "vaultWithdraw", "vault": USER, "user": USER, "requestedUsd": "10", "commission": "1", "closingCost": "0", "basis": "9", "netWithdrawnUsd": "9"}),
            json!({"type": "withdraw", "usdc": "10", "nonce": 1, "fee": "1"}),
            json!({"type": "send", "user": USER, "destination": USER, "sourceDex": "", "destinationDex": "spot", "token": "USDC", "amount": "10", "usdcValue": "10", "fee": "0", "nativeTokenFee": "0", "nonce": 2, "feeToken": "USDC"}),
            json!({"type": "deployGasAuction", "token": "HYPE", "amount": "100"}),
            json!({"type": "cStakingTransfer", "token": "HYPE", "amount": "50", "isDeposit": true}),
            json!({"type": "borrowLend", "token": "USDC", "operation": "supply", "amount": "100", "interestAmount": "0.5"}),
            json!({"type": "spotGenesis", "token": "PURR", "amount": "1000"}),
            json!({"type": "activateDexAbstraction", "dex": "xyz", "token": "USDC", "amount": "10"}),
            json!({"type": "vaultLeaderCommission", "user": USER, "usdc": "5"}),
            json!({"type": "hip3LiquidatorDeposit", "dex": "xyz", "amount": "100.5", "token": "USDC"}),
            json!({"type": "hip3LiquidatorWithdraw", "dex": "xyz", "amount": "50", "token": "USDC"}),
            json!({"type": "accountActivationGas", "token": "USDC", "amount": "1"}),
            json!({"type": "gossipPriorityGasAuction", "token": "HYPE", "amount": "0.25"}),
            json!({"type": "reserveRequestWeight", "weight": 1000, "usdc": "0.5"}),
        ];
        assert_eq!(samples.len(), 24);
        for (idx, delta) in samples.into_iter().enumerate() {
            let item = json!({ "time": idx as u64, "hash": "0x00", "delta": delta });
            let parsed: UserNonFundingLedgerUpdate = serde_json::from_value(item.clone())
                .unwrap_or_else(|e| panic!("failed to parse delta #{idx}: {e}"));
            assert_eq!(parsed.time, idx as u64);
            let roundtrip = serde_json::to_value(&parsed).unwrap();
            assert_eq!(roundtrip, item);
        }
    }

    #[tokio::test]
    async fn all_32_order_processing_statuses_roundtrip() {
        let names = [
            "open",
            "filled",
            "canceled",
            "triggered",
            "rejected",
            "marginCanceled",
            "vaultWithdrawalCanceled",
            "openInterestCapCanceled",
            "selfTradeCanceled",
            "reduceOnlyCanceled",
            "siblingFilledCanceled",
            "delistedCanceled",
            "liquidatedCanceled",
            "outcomeSettledCanceled",
            "scheduledCancel",
            "internalCancel",
            "tickRejected",
            "minTradeNtlRejected",
            "perpMarginRejected",
            "reduceOnlyRejected",
            "badAloPxRejected",
            "iocCancelRejected",
            "badTriggerPxRejected",
            "marketOrderNoLiquidityRejected",
            "positionIncreaseAtOpenInterestCapRejected",
            "positionFlipAtOpenInterestCapRejected",
            "tooAggressiveAtOpenInterestCapRejected",
            "openInterestIncreaseRejected",
            "insufficientSpotBalanceRejected",
            "oracleRejected",
            "perpMaxPositionRejected",
            "tooManyOpenOrdersRejected",
        ];
        assert_eq!(names.len(), 32);
        for name in names {
            let parsed: OrderProcessingStatus =
                serde_json::from_value(Value::String(name.to_owned())).unwrap();
            let serialized = serde_json::to_value(parsed).unwrap();
            assert_eq!(serialized, Value::String(name.to_owned()));
        }
    }

    #[tokio::test]
    async fn all_14_candle_intervals_and_unions_deserialize() {
        let intervals = [
            "1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h", "8h", "12h", "1d", "3d", "1w", "1M",
        ];
        for s in intervals {
            let parsed: CandleInterval = s.parse().unwrap();
            assert_eq!(parsed.to_string(), s);
            let json_val = serde_json::to_value(parsed).unwrap();
            assert_eq!(json_val, Value::String(s.to_owned()));
            let back: CandleInterval = serde_json::from_value(json_val).unwrap();
            assert_eq!(back, parsed);
        }
        assert!("2m".parse::<CandleInterval>().is_err());

        // VaultRelationship
        let _: VaultRelationship = serde_json::from_value(json!({"type": "normal"})).unwrap();
        let _: VaultRelationship = serde_json::from_value(json!({"type": "child"})).unwrap();
        let rel: VaultRelationship = serde_json::from_value(json!({
            "type": "parent",
            "data": { "childAddresses": [USER] }
        }))
        .unwrap();
        assert!(matches!(rel, VaultRelationship::Parent { .. }));

        // Leverage
        let iso: Leverage =
            serde_json::from_value(json!({"type": "isolated", "value": 5, "rawUsd": "123.45"}))
                .unwrap();
        assert!(matches!(iso, Leverage::Isolated { value: 5, .. }));
        let cross: Leverage = serde_json::from_value(json!({"type": "cross", "value": 20})).unwrap();
        assert_eq!(cross, Leverage::Cross { value: 20 });

        // SpotBalance (regular + outcome token without `token`)
        let regular: SpotBalance = serde_json::from_value(json!({
            "coin": "USDC", "token": 0, "total": "100", "hold": "0", "entryNtl": "100"
        }))
        .unwrap();
        assert_eq!(regular.token, Some(0));
        let outcome_bal: SpotBalance = serde_json::from_value(json!({
            "coin": "+12", "total": "5", "hold": "0", "entryNtl": "2.5"
        }))
        .unwrap();
        assert_eq!(outcome_bal.token, None);

        // EvmContract snake_case negative decimals
        let evm: EvmContract = serde_json::from_value(json!({
            "address": USER, "evm_extra_wei_decimals": -2
        }))
        .unwrap();
        assert_eq!(evm.evm_extra_wei_decimals, -2);

        // OutcomeTemplateRole (all 3 variants)
        let _: OutcomeTemplateRole = serde_json::from_value(json!("question")).unwrap();
        let _: OutcomeTemplateRole =
            serde_json::from_value(json!({"standaloneOutcome": {"sideNames": ["Yes", "No"]}}))
                .unwrap();
        let _: OutcomeTemplateRole =
            serde_json::from_value(json!({"questionOutcome": {"parent": "p1"}})).unwrap();

        // DelegatorHistoryDelta (all 3 variants)
        let _: DelegatorHistoryDelta = serde_json::from_value(
            json!({"delegate": {"validator": USER, "amount": "10", "isUndelegate": false}}),
        )
        .unwrap();
        let _: DelegatorHistoryDelta =
            serde_json::from_value(json!({"cDeposit": {"amount": "10"}})).unwrap();
        let _: DelegatorHistoryDelta =
            serde_json::from_value(json!({"withdrawal": {"amount": "10", "phase": "finalized"}}))
                .unwrap();

        // OrderStatusResponse (both variants)
        let _: OrderStatusResponse = serde_json::from_value(json!({"status": "unknownOid"})).unwrap();
        let _: OrderStatusResponse = serde_json::from_value(json!({
            "status": "order",
            "order": { "order": { "coin": "BTC", "side": "B", "limitPx": "50000", "sz": "1", "oid": 1, "timestamp": 1, "origSz": "1", "triggerCondition": "N/A", "isTrigger": false, "triggerPx": "0", "children": [], "isPositionTpsl": false, "reduceOnly": false, "orderType": "Limit", "tif": "Gtc", "cloid": null }, "status": "open", "statusTimestamp": 1 }
        })).unwrap();

        // UserRoleResponse (all 5 variants)
        for v in [
            json!({"role": "missing"}),
            json!({"role": "user"}),
            json!({"role": "vault"}),
            json!({"role": "agent", "data": {"user": USER}}),
            json!({"role": "subAccount", "data": {"master": USER}}),
        ] {
            let _: UserRoleResponse = serde_json::from_value(v).unwrap();
        }

        // ReferrerState (all 3 variants)
        for v in [
            json!({"stage": "needToCreateCode"}),
            json!({"stage": "needToTrade", "data": {"required": "10000"}}),
            json!({"stage": "ready", "data": {"code": "HL", "nReferrals": 0, "referralStates": []}}),
        ] {
            let _: ReferrerState = serde_json::from_value(v).unwrap();
        }

        // StakingLink (all 3 variants)
        for v in [
            json!({"type": "requested", "stakingUser": USER}),
            json!({"type": "tradingUser", "stakingUser": USER}),
            json!({"type": "stakingUser", "tradingUser": USER}),
        ] {
            let _: StakingLink = serde_json::from_value(v).unwrap();
        }

        // TwapHistoryStatus (all 6 variants)
        for v in [
            json!({"status": "finished"}),
            json!({"status": "activated"}),
            json!({"status": "terminated"}),
            json!({"status": "waitingForTrigger"}),
            json!({"status": "stopped"}),
            json!({"status": "error", "description": "failed"}),
        ] {
            let _: TwapHistoryStatus = serde_json::from_value(v).unwrap();
        }

        // ValidatorL1VoteAction (D, C, O all 6 sub-variants, E)
        for action in [
            json!({"D": "BTC"}),
            json!({"C": [USER]}),
            json!({"O": {"registerTokensAndStandaloneOutcome": {"quoteToken": 0, "nameAndDescription": ["n", "d"]}}}),
            json!({"O": {"registerTokensAndQuestion": {"quoteToken": 0, "questionNameAndDescription": ["q", "d"], "fallbackNameAndDescription": ["f", "d"], "namedOutcomes": [["a", "b"]]}}}),
            json!({"O": {"registerTemplate": {"id": "t1", "role": {"standaloneOutcome": {"sideNames": ["Yes", "No"]}}, "nameAndDescription": ["n", "d"], "keywordToHint": [["k", "string"]]}}}),
            json!({"O": {"settleOutcome": {"outcome": 1, "settleFraction": "1", "details": "ok"}}}),
            json!({"O": {"settleQuestion": {"question": 1, "settleFractionsAndDetails": [[1, ["1", "ok"]]]}}}),
            json!({"O": {"settleQuestion2": {"question": 1, "outcomeSettlements": [{"outcome": 1, "settleFraction": "1", "details": "ok", "nameAndDescription": ["n", "d"], "sideNames": ["Yes", "No"]}], "nameAndDescription": ["q", "d"]}}}),
            json!({"E": {"token": 0, "technicalStaker": USER, "treasuryStaker": USER, "treasuryEvmAddress": USER, "evmRebalanceContract": USER}}),
        ] {
            let _: ValidatorL1Vote = serde_json::from_value(json!({
                "expireTime": 1, "action": action, "votes": [USER], "quorumReached": true
            }))
            .unwrap();
        }

        // PerpDexSubDeployerFunction (named + hip3Star including blockPortfolioMargin)
        let _: PerpDexSubDeployerFunction = serde_json::from_value(json!("registerAsset")).unwrap();
        let _: PerpDexSubDeployerFunction =
            serde_json::from_value(json!({"hip3Star": "order"})).unwrap();
        let block_pm: PerpDexSubDeployerFunction =
            serde_json::from_value(json!({"hip3Star": "blockPortfolioMargin"})).unwrap();
        assert_eq!(
            block_pm,
            PerpDexSubDeployerFunction::Hip3Star {
                hip3_star: "blockPortfolioMargin".to_owned(),
            }
        );

        // PerpDex with funding premium formulas and external perp price bounds (present & omitted)
        let dex: PerpDex = serde_json::from_value(json!({
            "name": "xyz",
            "fullName": "XYZ",
            "deployer": USER,
            "oracleUpdater": null,
            "feeRecipient": null,
            "assetToStreamingOiCap": [],
            "subDeployers": [[{"hip3Star": "blockPortfolioMargin"}, [USER]]],
            "assetToFundingMultiplier": [],
            "assetToFundingInterestRate": [],
            "assetToFundingPremiumFormula": [["xyz:BTC", "s"], ["xyz:ETH", "m"]],
            "assetToExternalPerpPxBound": [["xyz:BTC", "0.05"], ["xyz:ETH", null]]
        }))
        .unwrap();
        assert_eq!(
            dex.asset_to_funding_premium_formula,
            Some(vec![
                ("xyz:BTC".to_owned(), "s".to_owned()),
                ("xyz:ETH".to_owned(), "m".to_owned()),
            ])
        );
        assert_eq!(
            dex.asset_to_external_perp_px_bound,
            Some(vec![
                ("xyz:BTC".to_owned(), Some("0.05".to_owned())),
                ("xyz:ETH".to_owned(), None),
            ])
        );
        let legacy_dex: PerpDex = serde_json::from_value(json!({"name": "legacy"})).unwrap();
        assert_eq!(legacy_dex.asset_to_funding_premium_formula, None);
        assert_eq!(legacy_dex.asset_to_external_perp_px_bound, None);

        // UserAbstraction (all 5 variants)
        for a in [
            "unifiedAccount",
            "portfolioMargin",
            "disabled",
            "default",
            "dexAbstraction",
        ] {
            let _: UserAbstraction = serde_json::from_value(Value::String(a.to_owned())).unwrap();
        }
    }

    #[tokio::test]
    async fn all_91_info_methods_dispatch_correct_wire_types() {
        const CLOID: &str = "0x00000000000000000000000000000001";
        let transport = MockTransport::new(|payload| {
            let ty = payload["type"].as_str().unwrap();
            match ty {
                "allBorrowLendReserveStates"
                | "allPerpMetas"
                | "approvedBuilders"
                | "candleSnapshot"
                | "delegations"
                | "delegatorHistory"
                | "delegatorRewards"
                | "extraAgents"
                | "frontendOpenOrders"
                | "fundingHistory"
                | "gossipRootIps"
                | "historicalOrders"
                | "leadingVaults"
                | "liquidatable"
                | "maxMarketOrderNtls"
                | "openOrders"
                | "outcomeTemplates"
                | "perpCategories"
                | "perpConciseAnnotations"
                | "perpDexs"
                | "perpsAtOpenInterestCap"
                | "portfolio"
                | "predictedFundings"
                | "recentTrades"
                | "twapHistory"
                | "userBorrowLendInterest"
                | "userFills"
                | "userFillsByTime"
                | "userFunding"
                | "userNonFundingLedgerUpdates"
                | "userTwapSliceFills"
                | "userTwapSliceFillsByTime"
                | "userVaultEquities"
                | "validatorL1Votes"
                | "validatorSummaries"
                | "vaultSummaries" => json!([]),
                "gossipPriorityAuctionStatus" => json!([[], []]),
                "metaAndAssetCtxs" | "spotMetaAndAssetCtxs" => json!([{}, []]),
                "maxBuilderFee" => json!(10),
                "isVip"
                | "l2Book"
                | "perpAnnotation"
                | "perpDexLimits"
                | "settledOutcome"
                | "subAccounts"
                | "subAccounts2"
                | "userDexAbstraction"
                | "userStarState"
                | "userToMultiSigSigners"
                | "vaultDetails" => json!(null),
                "orderStatus" => json!({"status": "unknownOid"}),
                "userRole" => json!({"role": "user"}),
                "userAbstraction" => json!("default"),
                _ => json!({}),
            }
        });
        let c = InfoClient::new(transport.clone());

        // Invoke all 91 methods!
        let _ = c.active_asset_data(ActiveAssetDataParams { coin: "BTC".into(), user: USER.into() }).await.unwrap();
        let _ = c.all_borrow_lend_reserve_states().await.unwrap();
        let _ = c.all_mids(None).await.unwrap();
        let _ = c.all_perp_metas().await.unwrap();
        let _ = c.approved_builders(USER).await.unwrap();
        let _ = c.borrow_lend_reserve_state(0).await.unwrap();
        let _ = c.borrow_lend_user_state(USER).await.unwrap();
        let candle_p = CandleSnapshotParams { coin: "BTC".into(), interval: CandleInterval::H1, start_time: 0, end_time: None };
        let _ = c.candle_snapshot(candle_p.clone()).await.unwrap();
        let _ = c.candle_snapshot_all(candle_p.clone(), None, None).await.unwrap();
        let _ = c.candle_snapshot_pages(candle_p, None, None).collect_all().await.unwrap();
        let _ = c.clearinghouse_state(USER).await.unwrap();
        let _ = c.delegations(USER).await.unwrap();
        let _ = c.delegator_history(USER).await.unwrap();
        let _ = c.delegator_rewards(USER).await.unwrap();
        let _ = c.delegator_summary(USER).await.unwrap();
        let _ = c.exchange_status().await.unwrap();
        let _ = c.extra_agents(USER).await.unwrap();
        let _ = c.frontend_open_orders(USER).await.unwrap();
        let fh_p = FundingHistoryParams { coin: "BTC".into(), start_time: 0, end_time: None };
        let _ = c.funding_history(fh_p.clone()).await.unwrap();
        let _ = c.funding_history_all(fh_p.clone(), None, None).await.unwrap();
        let _ = c.funding_history_pages(fh_p, None, None).collect_all().await.unwrap();
        let _ = c.gossip_priority_auction_status().await.unwrap();
        let _ = c.gossip_root_ips().await.unwrap();
        let _ = c.historical_orders(USER).await.unwrap();
        let _ = c.is_vip(USER).await.unwrap();
        let _ = c.l2_book("BTC").await.unwrap();
        let _ = c.leading_vaults(USER).await.unwrap();
        let _ = c.legal_check(USER).await.unwrap();
        let _ = c.liquidatable().await.unwrap();
        let _ = c.margin_table(0).await.unwrap();
        let _ = c.max_builder_fee(MaxBuilderFeeParams { user: USER.into(), builder: USER.into() }).await.unwrap();
        let _ = c.max_market_order_ntls().await.unwrap();
        let _ = c.meta(None).await.unwrap();
        let _ = c.meta_and_asset_ctxs(None).await.unwrap();
        let _ = c.open_orders(USER).await.unwrap();
        let _ = c.order_status(OrderStatusParams { user: USER.into(), oid: OidOrCloid::Cloid(CLOID.into()) }).await.unwrap();
        let _ = c.outcome_deployer_limits("venue1").await.unwrap();
        let _ = c.outcome_meta().await.unwrap();
        let _ = c.outcome_templates().await.unwrap();
        let _ = c.perp_annotation("BTC").await.unwrap();
        let _ = c.perp_categories().await.unwrap();
        let _ = c.perp_concise_annotations().await.unwrap();
        let _ = c.perp_deploy_auction_status().await.unwrap();
        let _ = c.perp_dex_limits("xyz").await.unwrap();
        let _ = c.perp_dexs().await.unwrap();
        let _ = c.perp_dexes().await.unwrap();
        let _ = c.perp_dex_status("xyz").await.unwrap();
        let _ = c.perps_at_open_interest_cap(None).await.unwrap();
        let _ = c.portfolio(USER).await.unwrap();
        let _ = c.predicted_fundings().await.unwrap();
        let _ = c.pre_transfer_check(PreTransferCheckParams { user: USER.into(), source: USER.into() }).await.unwrap();
        let _ = c.recent_trades("BTC").await.unwrap();
        let _ = c.referral(USER).await.unwrap();
        let _ = c.settled_outcome(1).await.unwrap();
        let _ = c.spot_clearinghouse_state(USER).await.unwrap();
        let _ = c.spot_deploy_state(USER).await.unwrap();
        let _ = c.spot_meta().await.unwrap();
        let _ = c.spot_meta_and_asset_ctxs().await.unwrap();
        let _ = c.spot_pair_deploy_auction_status().await.unwrap();
        let _ = c.sub_accounts(USER).await.unwrap();
        let _ = c.sub_accounts2(USER).await.unwrap();
        let _ = c.sub_accounts_v2(USER).await.unwrap();
        let _ = c.token_details(CLOID).await.unwrap();
        let _ = c.twap_history(USER).await.unwrap();
        let _ = c.usdc_routing().await.unwrap();
        let _ = c.user_abstraction(USER).await.unwrap();
        let _ = c.user_borrow_lend_interest(UserBorrowLendInterestParams { user: USER.into(), start_time: 0, end_time: None }).await.unwrap();
        let _ = c.user_dex_abstraction(USER).await.unwrap();
        let _ = c.user_fees(USER).await.unwrap();
        let _ = c.user_fills(USER).await.unwrap();
        let fills_p = UserFillsByTimeParams { user: USER.into(), start_time: 0, end_time: None, aggregate_by_time: None, reversed: None };
        let _ = c.user_fills_by_time(fills_p.clone()).await.unwrap();
        let _ = c.user_fills_by_time_all(fills_p.clone(), None, None).await.unwrap();
        let _ = c.user_fills_by_time_pages(fills_p, None, None).collect_all().await.unwrap();
        let _ = c.user_funding(USER).await.unwrap();
        let _ = c.user_non_funding_ledger_updates(USER).await.unwrap();
        let ledger_p = UserNonFundingLedgerUpdatesAllParams { user: USER.into(), start_time: 0, end_time: None };
        let _ = c.user_non_funding_ledger_updates_all(ledger_p.clone(), None, None).await.unwrap();
        let _ = c.user_non_funding_ledger_updates_pages(ledger_p, None, None).collect_all().await.unwrap();
        let _ = c.user_rate_limit(USER).await.unwrap();
        let _ = c.user_role(USER).await.unwrap();
        let _ = c.user_star_state(USER).await.unwrap();
        let _ = c.user_to_multi_sig_signers(USER).await.unwrap();
        let _ = c.user_twap_slice_fills(USER).await.unwrap();
        let twap_p = UserTwapSliceFillsByTimeParams { user: USER.into(), start_time: 0, end_time: None };
        let _ = c.user_twap_slice_fills_by_time(twap_p.clone()).await.unwrap();
        let _ = c.user_twap_slice_fills_by_time_all(twap_p.clone(), None, None).await.unwrap();
        let _ = c.user_twap_slice_fills_by_time_pages(twap_p, None, None).collect_all().await.unwrap();
        let _ = c.user_vault_equities(USER).await.unwrap();
        let _ = c.validator_l1_votes().await.unwrap();
        let _ = c.validator_summaries().await.unwrap();
        let _ = c.vault_details(USER).await.unwrap();
        let _ = c.vault_summaries().await.unwrap();
        let _ = c.web_data2(USER).await.unwrap();

        assert_eq!(transport.calls.lock().unwrap().len(), 91);
    }

    #[tokio::test]
    async fn user_star_state_handles_null_and_populated_responses() {
        let null_transport = MockTransport::new(|_| json!(null));
        let client_null = InfoClient::new(null_transport);
        assert_eq!(client_null.user_star_state(USER).await.unwrap(), None);

        let populated_transport = MockTransport::new(|_| {
            json!({
                "dexToState": [
                    ["nimb", null],
                    ["test", { "isReduceOnly": false, "isBackstopLiquidatorDepositAllowed": true }]
                ]
            })
        });
        let client_populated = InfoClient::new(populated_transport);
        let state = client_populated
            .user_star_state(USER)
            .await
            .unwrap()
            .expect("expected Some(UserStarStateResponse)");
        assert_eq!(
            state.dex_to_state,
            vec![
                ("nimb".to_owned(), None),
                (
                    "test".to_owned(),
                    Some(UserStarDexState {
                        is_reduce_only: false,
                        is_backstop_liquidator_deposit_allowed: true,
                    }),
                ),
            ]
        );
    }
}
