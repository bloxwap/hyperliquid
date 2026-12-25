//! Clock & runtime abstraction matching `src/transport/runtime.ts`.

use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

/// Runtime clock & randomness abstraction so elapsed-time logic stays monotonic and testable.
pub trait Runtime: Send + Sync {
    /// Wall-clock milliseconds since UNIX epoch (used ONLY for nonces & HTTP-date Retry-After).
    fn now_ms(&self) -> i64;

    /// Monotonic milliseconds since process/clock origin (used for TTLs, rate limits, EWMA, deadlines).
    fn monotonic_ms(&self) -> f64;

    /// Uniform random float in `[0.0, 1.0)`.
    fn random(&self) -> f64;
}

/// Production system runtime backed by `SystemTime` and `Instant`.
#[derive(Debug)]
pub struct SystemRuntime {
    origin: Instant,
    rng_state: AtomicU64,
}

impl Default for SystemRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemRuntime {
    pub fn new() -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15);
        Self {
            origin: Instant::now(),
            rng_state: AtomicU64::new(seed | 1),
        }
    }

    pub fn shared() -> Arc<dyn Runtime> {
        static INSTANCE: std::sync::OnceLock<Arc<dyn Runtime>> = std::sync::OnceLock::new();
        INSTANCE.get_or_init(|| Arc::new(Self::new())).clone()
    }
}

impl Runtime for SystemRuntime {
    #[inline]
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    #[inline]
    fn monotonic_ms(&self) -> f64 {
        self.origin.elapsed().as_secs_f64() * 1000.0
    }

    #[inline]
    fn random(&self) -> f64 {
        // Lock-free xorshift64* PRNG for jitter/backoff (not used for crypto).
        let mut x = self.rng_state.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        let out = x.wrapping_mul(0x2545_f491_4f6c_dd1d);
        ((out >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }
}

/// Deterministic virtual runtime for unit tests and hermetic benchmarks (mirrors `FakeRuntime`).
#[derive(Debug)]
pub struct FakeRuntime {
    state: Mutex<FakeState>,
}

#[derive(Debug)]
struct FakeState {
    wall_ms: i64,
    elapsed_ms: f64,
    random_val: f64,
}

impl FakeRuntime {
    pub fn new(wall_ms: i64) -> Self {
        Self {
            state: Mutex::new(FakeState {
                wall_ms,
                elapsed_ms: 0.0,
                random_val: 0.0,
            }),
        }
    }

    pub fn advance_ms(&self, delta_ms: f64) {
        if !delta_ms.is_finite() {
            return;
        }
        let mut s = self.state.lock();
        s.elapsed_ms += delta_ms;
        s.wall_ms = s.wall_ms.saturating_add(delta_ms as i64);
    }

    pub fn set_wall_ms(&self, wall_ms: i64) {
        self.state.lock().wall_ms = wall_ms;
    }

    pub fn set_random(&self, val: f64) {
        self.state.lock().random_val = val;
    }
}

impl Default for FakeRuntime {
    fn default() -> Self {
        Self::new(1_700_000_000_000)
    }
}

impl Runtime for FakeRuntime {
    fn now_ms(&self) -> i64 {
        self.state.lock().wall_ms
    }

    fn monotonic_ms(&self) -> f64 {
        self.state.lock().elapsed_ms
    }

    fn random(&self) -> f64 {
        self.state.lock().random_val
    }
}

/// Abort-aware async delay. Returns `true` if completed, `false` if cancelled.
pub async fn delay_ms(ms: u64, cancel: Option<&CancellationToken>) -> bool {
    if let Some(tok) = cancel {
        if tok.is_cancelled() {
            return false;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(ms)) => true,
            _ = tok.cancelled() => false,
        }
    } else {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        true
    }
}
