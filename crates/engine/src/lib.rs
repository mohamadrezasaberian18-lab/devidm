//! Devidm download engine.
//!
//! * `job`     — a single segmented, resumable, verified download
//! * `manager` — queue, scheduling, persistence, speed sampling, events
//! * `probe`   — server capability detection
//! * `fsutil`  — safe filenames, positional writes, atomic files
//! * `limiter` — shared token-bucket bandwidth limiting

pub mod category;
pub mod control;
pub mod error;
pub mod fsutil;
pub mod hf;
pub mod job;
pub mod limiter;
pub mod manager;
pub mod media;
pub mod mediatools;
pub mod probe;

pub use error::{EngineError, Result};
pub use job::{JobConfig, JobOutcome, JobShared, Phase, Segment};
pub use limiter::RateLimiter;
pub use manager::{AddRequest, BatchResult, DownloadGroup, Event, GroupTarget, Manager, Settings, TaskAction, TaskDetail, TaskStatus, TaskView};

use std::time::Duration;

#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub user_agent: String,
    /// e.g. `http://host:8080`, `socks5://host:1080`. None = system/env proxy.
    pub proxy: Option<String>,
    pub connect_timeout: Duration,
    /// Bind to IPv4 only (works around broken IPv6 routes).
    pub ipv4_only: bool,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            user_agent: format!("Devidm/{}", env!("CARGO_PKG_VERSION")),
            proxy: None,
            connect_timeout: Duration::from_secs(15),
            ipv4_only: false,
        }
    }
}

/// One pooled client is shared by every download so connections are reused per host.
pub fn build_client(o: &ClientOptions) -> Result<reqwest::Client> {
    let mut b = reqwest::Client::builder()
        .user_agent(&o.user_agent)
        .connect_timeout(o.connect_timeout)
        .pool_max_idle_per_host(32)
        .pool_idle_timeout(Duration::from_secs(60))
        // HTTP/1.1 on purpose: over HTTP/2 every range request would be multiplexed onto
        // ONE TCP connection, sharing a single congestion window and any per-connection
        // server cap, so extra "connections" could not add speed.
        .http1_only()
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::limited(10));
    if let Some(p) = o.proxy.as_deref().filter(|p| !p.trim().is_empty()) {
        b = b.proxy(reqwest::Proxy::all(p.trim())?);
    }
    if o.ipv4_only {
        b = b.local_address(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
    }
    Ok(b.build()?)
}
