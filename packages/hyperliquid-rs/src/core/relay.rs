//! Regional binary order book fan-out relay (`application/vnd.hypercore.book-v1`)
//! and streaming decoder.
//!
//! Byte-for-byte compatible with `packages/hyperliquid/src/core/relay.ts`.

use crate::core::book::{snapshot, CoreBook, CoreLevel, MAX_SAFE_INT};
use crate::errors::{HyperliquidError, Result};
use crate::transport::runtime::{Runtime, SystemRuntime};
use bytes::Bytes;
use futures_util::Stream;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// Media type for HyperCore binary v1 book relay streams.
pub const CONTENT_TYPE: &str = "application/vnd.hypercore.book-v1";

/// Alias of [`CONTENT_TYPE`] exported at the crate/core root without ambiguity.
pub const RELAY_CONTENT_TYPE: &str = CONTENT_TYPE;

/// Maximum buffered frames per regional consumer before eviction (matches TS `highWaterMark: 32`).
const CLIENT_HIGH_WATER_MARK: usize = 32;

/// Maximum concurrent cold waiters held per market in [`RegionalBookRelay::subscribe_when_ready`].
const MAX_COLD_WAITERS: usize = 256;

/// Encode a [`CoreBook`] frame in HyperCore binary v1 wire format (including the leading
/// 2-byte big-endian payload length prefix).
///
/// Wire format:
/// `u16_be(payload_len) || f64_be(base_time) || f64_be(book_time) || u8(bids_len) || u8(asks_len)
/// || repeat(u8(slot = side*20+index) || u32_be(n.unwrap_or(0)) || u8(px.len()) || px_bytes || u8(sz.len()) || sz_bytes)`
pub fn encode_relay_frame(book: &CoreBook, base: Option<&CoreBook>) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    // Reserve 2 bytes for u16_be payload_len.
    out.extend_from_slice(&[0u8; 2]);
    out.extend_from_slice(&base.map_or(0.0_f64, |b| b.time as f64).to_be_bytes());
    out.extend_from_slice(&(book.time as f64).to_be_bytes());
    out.push(book.levels[0].len() as u8);
    out.push(book.levels[1].len() as u8);

    for side in 0..2 {
        for (index, level) in book.levels[side].iter().enumerate() {
            if let Some(prev) = base.and_then(|b| b.levels[side].get(index)) {
                if level.n == prev.n && level.px == prev.px && level.sz == prev.sz {
                    continue;
                }
            }
            out.push((side * 20 + index) as u8);
            out.extend_from_slice(&level.n.unwrap_or(0).to_be_bytes());
            let px_bytes = level.px.as_bytes();
            let sz_bytes = level.sz.as_bytes();
            out.push(px_bytes.len() as u8);
            out.extend_from_slice(px_bytes);
            out.push(sz_bytes.len() as u8);
            out.extend_from_slice(sz_bytes);
        }
    }

    let payload_len = (out.len() - 2) as u16;
    out[0..2].copy_from_slice(&payload_len.to_be_bytes());
    out
}

/// Decode a single binary v1 relay frame payload (without the leading 2-byte length prefix)
/// relative to `prior`, verifying timestamp continuity, depth bounds, slot indices, and
/// [`snapshot`] book invariants.
pub fn decode_relay_frame(
    coin: &str,
    payload: &[u8],
    prior: Option<&CoreBook>,
) -> Result<CoreBook> {
    if payload.len() < 18 || payload.len() > 4094 {
        return Err(HyperliquidError::transport("Invalid regional frame size"));
    }

    let base = f64::from_be_bytes(payload[0..8].try_into().expect("8 bytes"));
    let time = f64::from_be_bytes(payload[8..16].try_into().expect("8 bytes"));
    let expected_base = prior.map_or(0.0_f64, |p| p.time as f64);

    if !base.is_finite()
        || !time.is_finite()
        || time.fract() != 0.0
        || time < 0.0
        || time > MAX_SAFE_INT as f64
        || base != expected_base
        || time <= base
    {
        return Err(HyperliquidError::transport("Regional stream discontinuity"));
    }

    let bids_len = payload[16] as usize;
    let asks_len = payload[17] as usize;
    if bids_len > 20 || asks_len > 20 {
        return Err(HyperliquidError::transport("Invalid regional depth"));
    }

    let mut levels: [Vec<Option<CoreLevel>>; 2] = [Vec::with_capacity(bids_len), Vec::with_capacity(asks_len)];
    for (side, &size) in [bids_len, asks_len].iter().enumerate() {
        if let Some(prev) = prior {
            for lvl in prev.levels[side].iter().take(size) {
                levels[side].push(Some(lvl.clone()));
            }
        }
        while levels[side].len() < size {
            levels[side].push(None);
        }
    }

    let mut pos = 18usize;
    let read_str = |pos: &mut usize| -> Result<String> {
        if *pos >= payload.len() {
            return Err(HyperliquidError::transport("Truncated regional level"));
        }
        let len = payload[*pos] as usize;
        *pos += 1;
        if len == 0 || *pos + len > payload.len() {
            return Err(HyperliquidError::transport("Truncated regional level"));
        }
        let s = std::str::from_utf8(&payload[*pos..*pos + len])
            .map_err(|_| HyperliquidError::transport("Truncated regional level"))?
            .to_owned();
        *pos += len;
        Ok(s)
    };

    while pos < payload.len() {
        let slot = payload[pos];
        pos += 1;
        let side = if slot < 20 { 0usize } else { 1usize };
        let index = (slot % 20) as usize;
        if slot >= 40 || index >= levels[side].len() {
            return Err(HyperliquidError::transport("Invalid level index"));
        }
        if pos + 4 > payload.len() {
            return Err(HyperliquidError::transport("Truncated regional level"));
        }
        let n = u32::from_be_bytes(payload[pos..pos + 4].try_into().expect("4 bytes"));
        pos += 4;
        let px = read_str(&mut pos)?;
        let sz = read_str(&mut pos)?;
        levels[side][index] = Some(CoreLevel {
            px,
            sz,
            n: if n > 0 { Some(n) } else { None },
        });
    }

    let mut resolved: [Vec<CoreLevel>; 2] = [Vec::with_capacity(bids_len), Vec::with_capacity(asks_len)];
    for side in 0..2 {
        for slot in levels[side].drain(..) {
            match slot {
                Some(lvl) => resolved[side].push(lvl),
                None => return Err(HyperliquidError::transport("Truncated regional level")),
            }
        }
    }

    snapshot(CoreBook {
        coin: coin.to_owned(),
        time: time as u64,
        levels: resolved,
    })
}

fn unavailable_error(status: u16) -> HyperliquidError {
    HyperliquidError::HttpRequest {
        message: format!("Regional stream unavailable ({status})"),
        status: Some(status),
        detail: None,
        request: None,
    }
}

struct ClientQueue {
    chunks: VecDeque<Bytes>,
    error: Option<String>,
    closed: bool,
    waker: Option<Waker>,
}

impl ClientQueue {
    fn new(initial: Bytes) -> Self {
        let mut chunks = VecDeque::with_capacity(CLIENT_HIGH_WATER_MARK);
        chunks.push_back(initial);
        Self {
            chunks,
            error: None,
            closed: false,
            waker: None,
        }
    }

    /// Push a delta frame. Returns `false` if the consumer hit high-water-mark and was evicted.
    fn push(&mut self, frame: Bytes) -> bool {
        if self.chunks.len() >= CLIENT_HIGH_WATER_MARK {
            self.chunks.clear();
            self.error = Some("Slow regional consumer".to_owned());
            if let Some(w) = self.waker.take() {
                w.wake();
            }
            return false;
        }
        self.chunks.push_back(frame);
        if let Some(w) = self.waker.take() {
            w.wake();
        }
        true
    }

    fn close(&mut self) {
        self.closed = true;
        if let Some(w) = self.waker.take() {
            w.wake();
        }
    }
}

struct Topic {
    book: Option<CoreBook>,
    clients: HashMap<u64, Arc<Mutex<ClientQueue>>>,
    waiting: HashMap<u64, oneshot::Sender<Result<RelayStream>>>,
}

impl Topic {
    fn new() -> Self {
        Self {
            book: None,
            clients: HashMap::new(),
            waiting: HashMap::new(),
        }
    }
}

struct RelayInner {
    next_id: u64,
    topics: HashMap<String, Topic>,
}

impl RelayInner {
    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }
}

/// Binary byte-chunk stream returned by [`RegionalBookRelay::subscribe`] and
/// [`RegionalBookRelay::subscribe_when_ready`].
///
/// Dropping the stream automatically unregisters the subscriber from the relay topic.
pub struct RelayStream {
    coin: String,
    client_id: u64,
    relay: Arc<Mutex<RelayInner>>,
    queue: Arc<Mutex<ClientQueue>>,
}

impl RelayStream {
    /// Content-Type header value for this binary book stream.
    pub const fn content_type(&self) -> &'static str {
        CONTENT_TYPE
    }
}

impl std::fmt::Debug for RelayStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayStream")
            .field("coin", &self.coin)
            .field("client_id", &self.client_id)
            .finish()
    }
}

impl Stream for RelayStream {
    type Item = Result<Bytes>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut q = self.queue.lock();
        if let Some(err) = q.error.take() {
            q.closed = true;
            return Poll::Ready(Some(Err(HyperliquidError::transport(err))));
        }
        if let Some(chunk) = q.chunks.pop_front() {
            return Poll::Ready(Some(Ok(chunk)));
        }
        if q.closed {
            return Poll::Ready(None);
        }
        q.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl Drop for RelayStream {
    fn drop(&mut self) {
        let mut inner = self.relay.lock();
        if let Some(topic) = inner.topics.get_mut(&self.coin) {
            topic.clients.remove(&self.client_id);
        }
    }
}

struct WaiterGuard {
    relay: Arc<Mutex<RelayInner>>,
    coin: String,
    waiter_id: u64,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let mut inner = self.relay.lock();
        if let Some(topic) = inner.topics.get_mut(&self.coin) {
            topic.waiting.remove(&self.waiter_id);
        }
    }
}

/// Bounded-market binary order book fan-out relay with slow-consumer eviction and
/// cold-start readiness holding.
pub struct RegionalBookRelay {
    max_age_ms: u64,
    runtime: Arc<dyn Runtime>,
    inner: Arc<Mutex<RelayInner>>,
}

impl std::fmt::Debug for RegionalBookRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let markets = self.inner.lock().topics.len();
        f.debug_struct("RegionalBookRelay")
            .field("markets", &markets)
            .field("max_age_ms", &self.max_age_ms)
            .finish()
    }
}

impl RegionalBookRelay {
    /// Create a relay serving the bounded set of `markets` with optional `max_age_ms` (default `2000`).
    pub fn new<I, S>(markets: I, max_age_ms: Option<u64>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::with_runtime(markets, max_age_ms, SystemRuntime::shared())
    }

    /// Create a relay with a custom [`Runtime`] clock.
    pub fn with_runtime<I, S>(markets: I, max_age_ms: Option<u64>, runtime: Arc<dyn Runtime>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut topics = HashMap::new();
        for market in markets {
            topics.insert(market.into(), Topic::new());
        }
        Self {
            max_age_ms: max_age_ms.unwrap_or(2000),
            runtime,
            inner: Arc::new(Mutex::new(RelayInner { next_id: 1, topics })),
        }
    }

    #[inline]
    fn is_fresh(&self, now: i64, book_time: u64) -> bool {
        let now_i128 = i128::from(now);
        let time_i128 = i128::from(book_time);
        now_i128 - time_i128 <= i128::from(self.max_age_ms) && time_i128 <= now_i128 + 1000
    }

    /// Publish a validated book update to subscribers.
    ///
    /// Returns `Ok(false)` if the market is untracked, timestamp is non-monotonic, older than
    /// `max_age_ms`, or more than 1000ms in the future; returns `Err` if the book fails validation.
    pub fn try_publish(&self, data: CoreBook) -> Result<bool> {
        let now = self.runtime.now_ms();
        {
            let inner = self.inner.lock();
            let Some(topic) = inner.topics.get(&data.coin) else {
                return Ok(false);
            };
            let prev_time = topic.book.as_ref().map_or(0, |b| b.time);
            if data.time <= prev_time || !self.is_fresh(now, data.time) {
                return Ok(false);
            }
        }

        let book = snapshot(data)?;
        let mut inner = self.inner.lock();

        // Re-check under lock after validation.
        let (delta, full, waiters_to_attach) = {
            let Some(topic) = inner.topics.get_mut(&book.coin) else {
                return Ok(false);
            };
            let prev_time = topic.book.as_ref().map_or(0, |b| b.time);
            if book.time <= prev_time || !self.is_fresh(now, book.time) {
                return Ok(false);
            }

            let delta = Bytes::from(encode_relay_frame(&book, topic.book.as_ref()));
            let full = if topic.waiting.is_empty() {
                None
            } else {
                Some(Bytes::from(encode_relay_frame(&book, None)))
            };
            topic.book = Some(book.clone());

            let mut evicted = Vec::new();
            for (&cid, client) in &topic.clients {
                if !client.lock().push(delta.clone()) {
                    evicted.push(cid);
                }
            }
            for cid in evicted {
                topic.clients.remove(&cid);
            }

            let waiters: Vec<oneshot::Sender<Result<RelayStream>>> =
                topic.waiting.drain().map(|(_, tx)| tx).collect();
            (delta, full, waiters)
        };
        let _ = delta;

        let mut rejected_streams = Vec::new();
        if let Some(initial) = full {
            for tx in waiters_to_attach {
                if tx.is_closed() {
                    continue;
                }
                let client_id = inner.alloc_id();
                let queue = Arc::new(Mutex::new(ClientQueue::new(initial.clone())));
                if let Some(topic) = inner.topics.get_mut(&book.coin) {
                    topic.clients.insert(client_id, Arc::clone(&queue));
                }
                let stream = RelayStream {
                    coin: book.coin.clone(),
                    client_id,
                    relay: Arc::clone(&self.inner),
                    queue,
                };
                if let Err(Ok(dropped_stream)) = tx.send(Ok(stream)) {
                    rejected_streams.push(dropped_stream);
                }
            }
        }
        drop(inner);
        drop(rejected_streams);

        Ok(true)
    }

    /// Publish a book update, returning `true` if accepted and fanned out, or `false` if
    /// invalid, untracked, stale, future-dated, or non-monotonic.
    pub fn publish(&self, data: CoreBook) -> bool {
        self.try_publish(data).unwrap_or(false)
    }

    /// Immediately attach a live binary stream for `coin`.
    ///
    /// Returns an HTTP-404 error if `coin` is not a configured market, or an HTTP-503 error
    /// if the market has no fresh snapshot within `max_age_ms`.
    pub fn subscribe(&self, coin: &str) -> Result<RelayStream> {
        let now = self.runtime.now_ms();
        let mut inner = self.inner.lock();
        let book = {
            let Some(topic) = inner.topics.get(coin) else {
                return Err(unavailable_error(404));
            };
            let Some(ref book) = topic.book else {
                return Err(unavailable_error(503));
            };
            if i128::from(now) - i128::from(book.time) > i128::from(self.max_age_ms) {
                return Err(unavailable_error(503));
            }
            book.clone()
        };

        let initial = Bytes::from(encode_relay_frame(&book, None));
        let client_id = inner.alloc_id();
        let queue = Arc::new(Mutex::new(ClientQueue::new(initial)));
        if let Some(topic) = inner.topics.get_mut(coin) {
            topic.clients.insert(client_id, Arc::clone(&queue));
        }

        Ok(RelayStream {
            coin: coin.to_owned(),
            client_id,
            relay: Arc::clone(&self.inner),
            queue,
        })
    }

    /// Hold a cold subscriber for up to `timeout_ms` (default `3000`) waiting for the first
    /// fresh snapshot so the stream starts immediately once published.
    ///
    /// Unknown markets immediately return 404; cancellations, timeouts, excess waiters
    /// (`>= 256` per market), and relay closure return 503.
    pub async fn subscribe_when_ready(
        &self,
        coin: &str,
        timeout_ms: Option<u64>,
        cancel: Option<CancellationToken>,
    ) -> Result<RelayStream> {
        let timeout = timeout_ms.unwrap_or(3000);
        if cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(unavailable_error(503));
        }

        let (waiter_id, rx) = {
            let now = self.runtime.now_ms();
            let mut inner = self.inner.lock();
            let maybe_book = {
                let Some(topic) = inner.topics.get(coin) else {
                    return Err(unavailable_error(404));
                };
                match &topic.book {
                    Some(b) if i128::from(now) - i128::from(b.time) <= i128::from(self.max_age_ms) => {
                        Some(b.clone())
                    }
                    _ => None,
                }
            };

            if let Some(book) = maybe_book {
                let initial = Bytes::from(encode_relay_frame(&book, None));
                let client_id = inner.alloc_id();
                let queue = Arc::new(Mutex::new(ClientQueue::new(initial)));
                if let Some(topic) = inner.topics.get_mut(coin) {
                    topic.clients.insert(client_id, Arc::clone(&queue));
                }
                return Ok(RelayStream {
                    coin: coin.to_owned(),
                    client_id,
                    relay: Arc::clone(&self.inner),
                    queue,
                });
            }

            if timeout == 0 {
                return Err(unavailable_error(503));
            }
            if inner
                .topics
                .get(coin)
                .map_or(true, |t| t.waiting.len() >= MAX_COLD_WAITERS)
            {
                return Err(unavailable_error(503));
            }

            let wid = inner.alloc_id();
            let (tx, rx) = oneshot::channel();
            if let Some(topic) = inner.topics.get_mut(coin) {
                topic.waiting.insert(wid, tx);
            }
            (wid, rx)
        };

        let _guard = WaiterGuard {
            relay: Arc::clone(&self.inner),
            coin: coin.to_owned(),
            waiter_id,
        };

        let sleep = tokio::time::sleep(Duration::from_millis(timeout));
        tokio::pin!(sleep);

        tokio::select! {
            biased;
            _ = async {
                match cancel.as_ref() {
                    Some(tok) => tok.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            } => Err(unavailable_error(503)),
            res = rx => match res {
                Ok(stream_res) => stream_res,
                Err(_) => Err(unavailable_error(503)),
            },
            _ = &mut sleep => Err(unavailable_error(503)),
        }
    }

    /// Close all active subscriber streams cleanly (after draining buffered frames) and
    /// release all waiting cold subscribers with 503.
    pub fn close(&self) {
        let mut inner = self.inner.lock();
        for (_, mut topic) in inner.topics.drain() {
            for (_, tx) in topic.waiting.drain() {
                let _ = tx.send(Err(unavailable_error(503)));
            }
            for (_, client) in topic.clients.drain() {
                client.lock().close();
            }
        }
    }
}

/// Streaming decoder produced by [`decode_regional_stream`].
pub struct RegionalBookStream<S> {
    coin: String,
    stream: Pin<Box<S>>,
    buf: Vec<u8>,
    prior: Option<CoreBook>,
    done: bool,
}

impl<S, B, E> Stream for RegionalBookStream<S>
where
    S: Stream<Item = std::result::Result<B, E>> + Send,
    B: AsRef<[u8]>,
    E: Into<HyperliquidError>,
{
    type Item = Result<CoreBook>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        if this.done {
            return Poll::Ready(None);
        }

        loop {
            if this.buf.len() >= 2 {
                let len = u16::from_be_bytes([this.buf[0], this.buf[1]]) as usize;
                if !(18..=4094).contains(&len) {
                    this.done = true;
                    return Poll::Ready(Some(Err(HyperliquidError::transport(
                        "Invalid regional frame size",
                    ))));
                }
                if this.buf.len() >= len + 2 {
                    let decoded = decode_relay_frame(
                        &this.coin,
                        &this.buf[2..len + 2],
                        this.prior.as_ref(),
                    );
                    this.buf.drain(..len + 2);
                    match decoded {
                        Ok(book) => {
                            this.prior = Some(book.clone());
                            return Poll::Ready(Some(Ok(book)));
                        }
                        Err(err) => {
                            this.done = true;
                            return Poll::Ready(Some(Err(err)));
                        }
                    }
                }
            }

            match this.stream.as_mut().poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => {
                    const MAX_REGIONAL_BUFFER: usize = 64 * 1024;
                    let bytes = chunk.as_ref();
                    if this.buf.len().saturating_add(bytes.len()) > MAX_REGIONAL_BUFFER {
                        this.done = true;
                        return Poll::Ready(Some(Err(HyperliquidError::transport(
                            "Invalid regional frame size",
                        ))));
                    }
                    this.buf.extend_from_slice(bytes);
                }
                Poll::Ready(Some(Err(err))) => {
                    this.done = true;
                    return Poll::Ready(Some(Err(err.into())));
                }
                Poll::Ready(None) => {
                    this.done = true;
                    if !this.buf.is_empty() {
                        return Poll::Ready(Some(Err(HyperliquidError::transport(
                            "Truncated regional stream",
                        ))));
                    }
                    return Poll::Ready(None);
                }
            }
        }
    }
}

/// Decode a regional binary v1 byte stream into a stream of validated [`CoreBook`] frames,
/// checking frame bounds (`18..=4094`), timestamp continuity, and truncated streams.
pub fn decode_regional_stream<S, B, E>(
    coin: impl Into<String>,
    byte_stream: S,
) -> RegionalBookStream<S>
where
    S: Stream<Item = std::result::Result<B, E>> + Send + 'static,
    B: AsRef<[u8]> + Send + 'static,
    E: Into<HyperliquidError> + Send + 'static,
{
    RegionalBookStream {
        coin: coin.into(),
        stream: Box::pin(byte_stream),
        buf: Vec::new(),
        prior: None,
        done: false,
    }
}
