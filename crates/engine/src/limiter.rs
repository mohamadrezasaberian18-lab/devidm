//! Token-bucket bandwidth limiter shared by any number of connections.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, Notify};

pub struct RateLimiter {
    /// Bytes per second. Zero means unlimited.
    rate: AtomicU64,
    state: Mutex<Bucket>,
    turn: AsyncMutex<()>,
    changed: Notify,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

impl RateLimiter {
    pub fn new(bytes_per_sec: u64) -> Self {
        Self {
            rate: AtomicU64::new(bytes_per_sec),
            state: Mutex::new(Bucket { tokens: 0.0, last: Instant::now() }),
            turn: AsyncMutex::new(()),
            changed: Notify::new(),
        }
    }

    pub fn unlimited() -> Self {
        Self::new(0)
    }

    pub fn set_rate(&self, bytes_per_sec: u64) {
        let mut b = self.state.lock().unwrap();
        self.rate.store(bytes_per_sec, Ordering::Relaxed);
        b.tokens = 0.0;
        b.last = Instant::now();
        self.changed.notify_one();
    }

    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    /// Take short FIFO turns and charge only when tokens are available. Cancelling a
    /// paused worker drops its turn without leaving debt for unrelated downloads.
    pub async fn acquire(&self, mut n: usize) {
        while n > 0 && self.rate() > 0 {
            let _turn = self.turn.lock().await;
            loop {
                let wait = {
                    let mut b = self.state.lock().unwrap();
                    let rate = self.rate();
                    if rate == 0 {
                        return;
                    }
                    let now = Instant::now();
                    let elapsed = now.duration_since(b.last).as_secs_f64();
                    b.last = now;
                    let slice = n.min((rate / 8).max(1) as usize);
                    let burst = (rate as f64 * 0.25).max(1.0);
                    b.tokens = (b.tokens + elapsed * rate as f64).min(burst);
                    if b.tokens >= slice as f64 {
                        b.tokens -= slice as f64;
                        n -= slice;
                        break;
                    }
                    Duration::from_secs_f64((slice as f64 - b.tokens) / rate as f64)
                };
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = self.changed.notified() => {}
                }
            }
        }
    }
}
