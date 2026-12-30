//! One download: probe → plan segments → parallel ranged workers with dynamic splitting
//! → crash-safe checkpoints → size/hash verification → atomic finalisation.

use crate::error::{EngineError, Result};
use crate::fsutil::{self, meta_path_for, part_path_for, sanitize_filename, write_all_at};
use crate::limiter::RateLimiter;
use crate::probe::{self, ProbeInfo};
use futures_util::StreamExt;
use reqwest::{header, Client, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const UNKNOWN: u64 = u64::MAX;
const WRITE_BUF: usize = 512 * 1024;
const CHECKPOINT_EVERY: Duration = Duration::from_secs(2);
/// Connection ceiling for a new desktop or standalone download.
pub const DEFAULT_CONNECTIONS: usize = 32;
pub const DEFAULT_MIN_SEGMENT: u64 = 512 * 1024;
const FIRST_RANGE: u64 = 1024 * 1024;
const INITIAL_CONNECTIONS: usize = 4;
/// How often the connection controller samples aggregate throughput.
const SAMPLE_EVERY: Duration = Duration::from_millis(200);
/// Speed must rise by this factor after adding connections to count as an improvement.
const GAIN_THRESHOLD: f64 = 1.10;
/// Consecutive non-improving steps before the link is treated as saturated.
const PLATEAU_STEPS: u32 = 2;
/// Retry a saturated link after ten seconds, independent of timer jitter.
const REPROBE_SECS: f64 = 10.0;
/// If the last step raised speed at least this fraction of linearly, double next time.
const LINEAR_EFFICIENCY: f64 = 0.7;

#[derive(Debug, Clone)]
pub struct JobConfig {
    pub url: String,
    pub dir: PathBuf,
    pub file_name: Option<String>,
    /// Maximum parallel connections for this download.
    pub connections: usize,
    pub headers: Vec<(String, String)>,
    pub expected_sha256: Option<String>,
    /// Compute SHA-256 even without an expected value (shown to the user).
    pub compute_sha256: bool,
    pub max_retries: u32,
    /// Never split work into pieces smaller than this.
    pub min_segment: u64,
    pub stall_timeout: Duration,
}

impl JobConfig {
    pub fn new(url: impl Into<String>, dir: impl Into<PathBuf>) -> Self {
        Self {
            url: url.into(),
            dir: dir.into(),
            file_name: None,
            connections: DEFAULT_CONNECTIONS,
            headers: Vec::new(),
            expected_sha256: None,
            compute_sha256: false,
            max_retries: 10,
            min_segment: DEFAULT_MIN_SEGMENT,
            stall_timeout: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Segment {
    pub start: u64,
    /// Inclusive. `u64::MAX` when the size is unknown.
    pub end: u64,
    /// Next byte not yet written to disk.
    pub pos: u64,
    /// Set when an unknown-length stream reached EOF.
    #[serde(default)]
    pub done: bool,
    /// Next byte not yet received (pos ≤ cursor). Runtime only.
    #[serde(skip)]
    cursor: u64,
    #[serde(skip)]
    pub active: bool,
}

impl Segment {
    fn new(start: u64, end: u64) -> Self {
        Self { start, end, pos: start, cursor: start, done: false, active: false }
    }
    pub fn is_complete(&self) -> bool {
        self.done || (self.end != UNKNOWN && self.pos > self.end)
    }
    pub fn len(&self) -> Option<u64> {
        (self.end != UNKNOWN).then(|| (self.end + 1).saturating_sub(self.start))
    }
    pub fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Checkpoint {
    version: u32,
    url: String,
    total: Option<u64>,
    accepts_ranges: bool,
    etag: Option<String>,
    last_modified: Option<String>,
    segments: Vec<Segment>,
}

impl Checkpoint {
    fn load(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        let cp: Checkpoint = serde_json::from_slice(&bytes).ok()?;
        (cp.version == 1).then_some(cp)
    }

    /// Can we safely continue writing into the existing part file?
    fn still_valid_for(&self, info: &ProbeInfo, url: &str) -> bool {
        if !self.accepts_ranges
            || !info.accepts_ranges
            || self.total != info.total
            || self.etag != info.etag
            || self.last_modified != info.last_modified
            || (self.url != url && self.etag.is_none() && self.last_modified.is_none())
        {
            return false;
        }
        // Split segments are appended out of order. Never resume from a checkpoint
        // with gaps, overlaps, or cursors outside the pre-sized part file.
        let mut segments: Vec<_> = self.segments.iter().collect();
        segments.sort_unstable_by_key(|s| s.start);
        let mut offset = 0;
        for s in segments {
            if s.start != offset
                || s.end == UNKNOWN
                || s.end < s.start
                || s.done
                || s.pos < s.start
                || s.pos > s.end + 1
            {
                return false;
            }
            offset = s.end + 1;
        }
        self.total == Some(offset)
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Idle = 0,
    Probing = 1,
    Downloading = 2,
    Verifying = 3,
    Finalizing = 4,
}

/// Live state shared between the engine and observers (UI, CLI).
#[derive(Default)]
pub struct JobShared {
    pub downloaded: AtomicU64,
    /// `u64::MAX` when unknown.
    pub total: AtomicU64,
    pub active_connections: AtomicU32,
    /// Highest number of simultaneous connections reached by this run.
    pub peak_connections: AtomicU32,
    worker_share: AtomicU32,
    pub retries: AtomicU32,
    phase: AtomicU8,
    pub segments: Mutex<Vec<Segment>>,
    pub info: Mutex<Option<ProbeInfo>>,
    pub final_path: Mutex<Option<PathBuf>>,
    pub notices: Mutex<Vec<String>>,
}

impl JobShared {
    pub fn new() -> Arc<Self> {
        let s = Self::default();
        s.total.store(UNKNOWN, Ordering::Relaxed);
        Arc::new(s)
    }
    /// A browser, CLI or desktop request still sets an upper bound. The manager
    /// can lower the growth target while other files share the same host.
    pub(crate) fn set_worker_share(&self, share: usize) {
        self.worker_share.store(share.clamp(1, DEFAULT_CONNECTIONS) as u32, Ordering::Relaxed);
    }

    pub(crate) fn worker_target(&self, ceiling: usize) -> usize {
        match self.worker_share.load(Ordering::Relaxed) {
            0 => ceiling, // standalone CLI transfer
            share => ceiling.min(share as usize),
        }
    }

    pub fn phase(&self) -> Phase {
        match self.phase.load(Ordering::Relaxed) {
            1 => Phase::Probing,
            2 => Phase::Downloading,
            3 => Phase::Verifying,
            4 => Phase::Finalizing,
            _ => Phase::Idle,
        }
    }
    pub(crate) fn set_phase(&self, p: Phase) {
        self.phase.store(p as u8, Ordering::Relaxed);
    }
    pub fn total(&self) -> Option<u64> {
        let t = self.total.load(Ordering::Relaxed);
        (t != UNKNOWN).then_some(t)
    }
    fn notice(&self, msg: impl Into<String>) {
        self.notices.lock().unwrap().push(msg.into());
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct JobOutcome {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: Option<String>,
    /// True when a caller-supplied checksum matched.
    pub checksum_verified: bool,
}

struct Ctx {
    client: Client,
    url: String,
    headers: header::HeaderMap,
    initial: Mutex<Option<reqwest::Response>>,
    etag: Option<String>,
    last_modified: Option<String>,
    file: Arc<File>,
    shared: Arc<JobShared>,
    cancel: CancellationToken,
    limiters: Vec<Arc<RateLimiter>>,
    accepts_ranges: bool,
    total: Option<u64>,
    min_segment: u64,
    max_retries: u32,
    stall: Duration,
    /// Workers still alive. A throttled worker may retire only while others remain, so a
    /// download adapts to per-IP connection limits without ever dropping to zero.
    live_workers: AtomicU32,
    split_after: std::time::Instant,
    throttle_noticed: std::sync::atomic::AtomicBool,
}

/// Run (or resume) a download to completion. `resume_path` is the final path chosen on a
/// previous run; its `.devidm-meta` checkpoint is reused when the server file is unchanged.
pub async fn run(
    client: &Client,
    cfg: &JobConfig,
    shared: Arc<JobShared>,
    resume_path: Option<PathBuf>,
    cancel: CancellationToken,
    limiters: Vec<Arc<RateLimiter>>,
) -> Result<JobOutcome> {
    let url = probe::parse_url(&cfg.url)?;
    shared.set_phase(Phase::Probing);
    let mut attempt = 0u32;
    let first_bytes = if resume_path.is_some() {
        Some(1) // validate the saved file before scheduling the missing ranges
    } else if cfg.connections <= 1 {
        None // a single stream can reuse the entire response, regardless of file size
    } else {
        Some(FIRST_RANGE)
    };
    let (info, response, latency) = loop {
        let started = std::time::Instant::now();
        let r = tokio::select! {
            r = tokio::time::timeout(cfg.stall_timeout, probe::begin(client, &url, &cfg.headers, first_bytes)) =>
                r.unwrap_or_else(|_| Err(EngineError::Stalled(cfg.stall_timeout.as_secs()))),
            _ = cancel.cancelled() => return Err(EngineError::Cancelled),
        };
        match r {
            Ok((info, response)) => break (info, response, started.elapsed()),
            Err(e) if e.is_retryable() && attempt < cfg.max_retries.min(5) => {
                attempt += 1;
                shared.retries.fetch_add(1, Ordering::Relaxed);
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(500u64 << attempt)) => {}
                    _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                }
            }
            Err(e) => return Err(e),
        }
    };
    *shared.info.lock().unwrap() = Some(info.clone());

    let initial = if resume_path.is_none() || !info.accepts_ranges { Some(response) } else { None };
    let mut checkpoint = None;
    let mut reservation = None;
    let final_path = match resume_path {
        Some(p) => {
            let meta = meta_path_for(&p);
            match Checkpoint::load(&meta) {
                Some(cp)
                    if cp.still_valid_for(&info, &cfg.url)
                        && std::fs::metadata(part_path_for(&p)).is_ok_and(|f| Some(f.len()) == info.total) =>
                {
                    checkpoint = Some(cp)
                }
                Some(_) => {
                    shared.notice("Server file changed or does not support resuming; restarting from the beginning.")
                }
                None if part_path_for(&p).exists() => {
                    shared.notice("No valid checkpoint found; restarting from the beginning.")
                }
                None => {}
            }
            p
        }
        None => {
            tokio::fs::create_dir_all(&cfg.dir).await?;
            let name = cfg.file_name.as_deref().map(sanitize_filename).unwrap_or_else(|| info.filename.clone());
            let dir = cfg.dir.clone();
            let (path, file) =
                tokio::task::spawn_blocking(move || fsutil::reserve_part(&dir, &name)).await.expect("reserve part")?;
            reservation = Some(file);
            path
        }
    };
    if let Some(parent) = final_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    *shared.final_path.lock().unwrap() = Some(final_path.clone());
    let part = part_path_for(&final_path);
    let meta = meta_path_for(&final_path);

    let file = {
        let fresh = checkpoint.is_none();
        let checkpoint_path = meta.clone();
        let part = part.clone();
        let total = info.total;
        tokio::task::spawn_blocking(move || -> std::io::Result<File> {
            // A restart must invalidate the old checkpoint *before* truncating data.
            // A crash between truncation and the next save must not restore stale offsets.
            if fresh && reservation.is_none() {
                forget_checkpoint(&checkpoint_path)?;
            }
            let f = match reservation {
                Some(file) => file,
                None => std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(fresh).open(&part)?,
            };
            if fresh {
                set_sparse(&f);
            }
            if let Some(t) = total {
                if f.metadata()?.len() != t {
                    f.set_len(t)?; // reserve now so "disk full" surfaces immediately
                }
            }
            Ok(f)
        })
        .await
        .expect("open task panicked")?
    };
    let file = Arc::new(file);

    // Keep the first response useful in full even if later workers split into
    // smaller pieces. Small files need no additional requests for metadata.
    let full_chunks = info.total.unwrap_or(0) / FIRST_RANGE;
    let initial_count =
        shared.worker_target(cfg.connections.clamp(1, INITIAL_CONNECTIONS)).min(full_chunks.max(1) as usize);
    let segments = match checkpoint {
        Some(cp) => cp
            .segments
            .into_iter()
            .map(|mut s| {
                s.cursor = s.pos;
                s.active = false;
                s
            })
            .collect(),
        // Plan only as many pieces as the connections we start with; more appear by
        // splitting when connections are added. Fewer requests = friendlier to rate limits.
        None => plan_segments(info.total, info.accepts_ranges, initial_count, cfg.min_segment),
    };
    let already: u64 = segments.iter().map(|s| s.pos - s.start).sum();
    shared.downloaded.store(already, Ordering::Relaxed);
    shared.total.store(info.total.unwrap_or(UNKNOWN), Ordering::Relaxed);
    *shared.segments.lock().unwrap() = segments;

    // Never open more connections than the file can use.
    let workers = if info.accepts_ranges && info.total.is_some_and(|t| t > FIRST_RANGE) {
        let segments = (info.total.unwrap_or(0) / cfg.min_segment.max(64 * 1024)).max(1);
        cfg.connections.clamp(1, 64).min(segments as usize)
    } else {
        1
    };
    // A fast first response can finish while its peers are still waiting for
    // headers. Splitting one of those ranges would add another round trip.
    // Keep idle checkpoint ranges claimable immediately and allow new splits
    // by the controller's first measurement, even on a very slow handshake.
    let split_grace = if initial.is_some() { (latency * 2).min(SAMPLE_EVERY * 2) } else { Duration::ZERO };
    let job_cancel = cancel.child_token();
    let ctx = Arc::new(Ctx {
        client: client.clone(),
        url: info.final_url.clone(),
        headers: probe::headers_for_final(&url, &info.final_url, &cfg.headers),
        initial: Mutex::new(initial),
        etag: info.etag.clone(),
        last_modified: info.last_modified.clone(),
        file: file.clone(),
        shared: shared.clone(),
        cancel: job_cancel.clone(),
        limiters,
        accepts_ranges: info.accepts_ranges,
        total: info.total,
        min_segment: cfg.min_segment.max(64 * 1024),
        max_retries: cfg.max_retries,
        stall: cfg.stall_timeout,
        live_workers: AtomicU32::new(0),
        split_after: std::time::Instant::now() + split_grace,
        throttle_noticed: false.into(),
    });

    let cp_template = Checkpoint {
        version: 1,
        url: cfg.url.clone(),
        total: info.total,
        accepts_ranges: info.accepts_ranges,
        etag: info.etag.clone(),
        last_modified: info.last_modified.clone(),
        segments: Vec::new(),
    };
    let cp_template = Arc::new(cp_template);

    shared.set_phase(Phase::Downloading);
    let saver = {
        let (shared, file, meta, tpl, stop) =
            (shared.clone(), file.clone(), meta.clone(), cp_template.clone(), job_cancel.clone());
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(CHECKPOINT_EVERY) => {}
                    _ = stop.cancelled() => return,
                }
                let _ = save_checkpoint(&shared, &file, &meta, &tpl).await;
            }
        })
    };

    // Throughput-driven connection control. Start with a few connections, then add more
    // only while the aggregate speed keeps rising: a server that caps speed per connection
    // gets as many connections as it takes to fill the line, while a link that is already
    // saturated is not hit with requests that cannot make it faster. HTTP 429/503 stops
    // growth for good (see try_retire).
    let mut set = tokio::task::JoinSet::new();
    let mut spawned = 0usize;
    let spawn_worker = |set: &mut tokio::task::JoinSet<Result<()>>| {
        let c = ctx.clone();
        c.live_workers.fetch_add(1, Ordering::Relaxed);
        set.spawn(async move { worker(c).await });
    };
    while spawned < workers.min(initial_count) {
        spawn_worker(&mut set);
        spawned += 1;
    }
    let mut ctl = RampController::new(shared.downloaded.load(Ordering::Relaxed));
    let mut sample = tokio::time::interval(SAMPLE_EVERY);
    sample.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    sample.tick().await;
    let mut last_sample = std::time::Instant::now();
    let mut previous_bytes = shared.downloaded.load(Ordering::Relaxed);
    let mut failure: Option<EngineError> = None;
    loop {
        let res = tokio::select! {
            r = set.join_next() => match r { Some(r) => r, None => break },
            _ = sample.tick(), if spawned < workers => {
                let target = shared.worker_target(workers);
                let elapsed = last_sample.elapsed().as_secs_f64();
                last_sample = std::time::Instant::now();
                let bytes = shared.downloaded.load(Ordering::Relaxed);
                let rate = bytes.saturating_sub(previous_bytes) as f64 / elapsed.max(0.001);
                previous_bytes = bytes;
                let at_limit = ctx.limiters.iter().any(|l| l.rate() > 0 && rate >= l.rate() as f64 * 0.9);
                if spawned >= target || at_limit {
                    // No new workers were tried. Start from a fresh baseline
                    // when a peer finishes or the user lifts the speed limit.
                    ctl = RampController::new(bytes);
                    continue;
                }
                let add = ctl.on_sample(bytes, elapsed, spawned);
                if add > 0 && !ctx.throttle_noticed.load(Ordering::Relaxed) && !job_cancel.is_cancelled() && has_spare_work(&ctx) {
                    for _ in 0..add.min(target - spawned) {
                        spawn_worker(&mut set);
                        spawned += 1;
                    }
                }
                continue;
            }
        };
        match res.expect("worker panicked") {
            Ok(()) => {}
            Err(EngineError::Cancelled) => {}
            Err(e) => {
                if failure.is_none() {
                    failure = Some(e);
                }
                job_cancel.cancel(); // stop siblings; partial data is checkpointed
            }
        }
    }
    job_cancel.cancel();
    let _ = saver.await;
    drop(ctx);
    shared.active_connections.store(0, Ordering::Relaxed);

    let complete = shared.segments.lock().unwrap().iter().all(Segment::is_complete);
    if !complete || failure.is_some() || cancel.is_cancelled() {
        // A changed file or inconsistent byte offsets invalidate the saved ranges.
        if matches!(failure, Some(EngineError::RemoteChanged | EngineError::BadRange)) {
            forget_checkpoint(&meta)?;
        } else {
            save_checkpoint(&shared, &file, &meta, &cp_template).await?;
        }
        shared.set_phase(Phase::Idle);
        return Err(failure.unwrap_or(EngineError::Cancelled));
    }

    // ---- verification ----
    shared.set_phase(Phase::Verifying);
    let received = {
        let segs = shared.segments.lock().unwrap();
        segs.iter().map(|s| s.pos).max().unwrap_or(0)
    };
    let size = match info.total {
        Some(t) => t,
        None => {
            let f = file.clone();
            tokio::task::spawn_blocking(move || f.set_len(received)).await.expect("join")?;
            shared.total.store(received, Ordering::Relaxed);
            received
        }
    };
    let on_disk = file.metadata()?.len();
    if on_disk != size || (info.total.is_some() && received != size) {
        forget_checkpoint(&meta)?;
        return Err(EngineError::SizeMismatch { expected: size, actual: received.min(on_disk) });
    }
    {
        let f = file.clone();
        tokio::task::spawn_blocking(move || f.sync_all()).await.expect("join")?;
    }

    let want_hash = cfg.expected_sha256.as_ref().map(|h| h.trim().to_ascii_lowercase());
    let mut sha = None;
    let mut verified = false;
    if want_hash.is_some() || cfg.compute_sha256 {
        let p = part.clone();
        let c = cancel.clone();
        let result = tokio::task::spawn_blocking(move || sha256_file(&p, &c)).await.expect("join");
        if result.is_err() {
            save_checkpoint(&shared, &file, &meta, &cp_template).await?;
            shared.set_phase(Phase::Idle);
        }
        let digest = result?;
        if let Some(want) = &want_hash {
            if *want != digest {
                // Never trust a previous on-disk prefix after a checksum failure.
                forget_checkpoint(&meta)?;
                shared.set_phase(Phase::Idle);
                return Err(EngineError::ChecksumMismatch { expected: want.clone(), actual: digest });
            }
            verified = true;
        }
        sha = Some(digest);
    }

    // ---- finalisation ----
    if cancel.is_cancelled() {
        save_checkpoint(&shared, &file, &meta, &cp_template).await?;
        shared.set_phase(Phase::Idle);
        return Err(EngineError::Cancelled);
    }
    drop(file);
    shared.set_phase(Phase::Finalizing);
    let dest =
        tokio::task::spawn_blocking(move || fsutil::finish_part(&part, &final_path)).await.expect("finish part")?;
    let _ = tokio::fs::remove_file(&meta).await;
    *shared.final_path.lock().unwrap() = Some(dest.clone());
    shared.set_phase(Phase::Idle);
    Ok(JobOutcome { path: dest, size, sha256: sha, checksum_verified: verified })
}

/// Remove a download's part file and checkpoint (used when the user deletes an unfinished task).
pub fn discard_partial(final_path: &Path) {
    let _ = std::fs::remove_file(part_path_for(final_path));
    let _ = std::fs::remove_file(meta_path_for(final_path));
}

pub fn plan_segments(total: Option<u64>, ranges: bool, connections: usize, min_segment: u64) -> Vec<Segment> {
    match total {
        Some(0) => Vec::new(),
        Some(t) if ranges => {
            let n = (t / min_segment.max(1)).clamp(1, connections.max(1) as u64);
            let size = t / n;
            (0..n)
                .map(|i| {
                    let start = i * size;
                    let end = if i == n - 1 { t - 1 } else { start + size - 1 };
                    Segment::new(start, end)
                })
                .collect()
        }
        Some(t) => vec![Segment::new(0, t - 1)],
        None => vec![Segment::new(0, UNKNOWN)],
    }
}

fn forget_checkpoint(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

async fn save_checkpoint(shared: &JobShared, file: &Arc<File>, meta: &Path, tpl: &Checkpoint) -> Result<()> {
    // Snapshot first, then fsync data, then write metadata: the checkpoint never claims
    // bytes that might still be sitting in the OS cache after a power loss.
    let segments = shared.segments.lock().unwrap().clone();
    let cp = Checkpoint {
        version: tpl.version,
        url: tpl.url.clone(),
        total: tpl.total,
        accepts_ranges: tpl.accepts_ranges,
        etag: tpl.etag.clone(),
        last_modified: tpl.last_modified.clone(),
        segments,
    };
    let bytes = serde_json::to_vec(&cp).expect("serialize checkpoint");
    let (file, meta) = (file.clone(), meta.to_path_buf());
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        file.sync_data()?;
        fsutil::atomic_write(&meta, &bytes)
    })
    .await
    .expect("join")?;
    Ok(())
}

enum SegmentResult {
    Finished,
    Retired,
}

async fn worker(ctx: Arc<Ctx>) -> Result<()> {
    loop {
        if ctx.cancel.is_cancelled() {
            ctx.live_workers.fetch_sub(1, Ordering::Relaxed);
            return Err(EngineError::Cancelled);
        }
        let idx = {
            let mut segments = ctx.shared.segments.lock().unwrap();
            let Some(idx) = claim(&ctx, &mut segments) else {
                // Commit our exit while holding the same lock used to release a
                // throttled range. Never leave a worker counting on a departed peer.
                ctx.live_workers.fetch_sub(1, Ordering::Relaxed);
                return Ok(());
            };
            idx
        };
        let now = ctx.shared.active_connections.fetch_add(1, Ordering::Relaxed) + 1;
        ctx.shared.peak_connections.fetch_max(now, Ordering::Relaxed);
        let r = download_segment(&ctx, idx).await;
        ctx.shared.active_connections.fetch_sub(1, Ordering::Relaxed);
        if matches!(r, Ok(SegmentResult::Retired)) {
            // The range has already been released. A peer may own it now.
            return Ok(());
        }
        ctx.shared.segments.lock().unwrap()[idx].active = false;
        if let Err(e) = r {
            ctx.live_workers.fetch_sub(1, Ordering::Relaxed);
            return Err(e);
        }
    }
}

/// Hand a throttled segment to another live connection. The final worker must
/// retry or report the server's error, even if its retry budget is zero.
fn try_retire(ctx: &Ctx, idx: usize) -> bool {
    let mut segs = ctx.shared.segments.lock().unwrap();
    if !ctx.throttle_noticed.swap(true, Ordering::Relaxed) {
        ctx.shared.notice("The server limits parallel connections. Devidm stopped adding connections.");
    }
    if ctx.live_workers.load(Ordering::Relaxed) <= 1 {
        return false;
    }
    ctx.live_workers.fetch_sub(1, Ordering::Relaxed);
    segs[idx].active = false;
    true
}

/// Is there work a new connection could take (an idle segment or a splittable one)?
fn has_spare_work(ctx: &Ctx) -> bool {
    let segs = ctx.shared.segments.lock().unwrap();
    segs.iter().any(|s| !s.active && !s.is_complete())
        || (ctx.accepts_ranges
            && std::time::Instant::now() >= ctx.split_after
            && segs
                .iter()
                .any(|s| s.active && s.end != UNKNOWN && (s.end + 1).saturating_sub(s.cursor) >= ctx.min_segment * 2))
}

/// Take an idle unfinished segment, or split the largest in-flight one (work stealing).
fn claim(ctx: &Ctx, segs: &mut Vec<Segment>) -> Option<usize> {
    if let Some(i) = segs.iter().position(|s| !s.active && !s.is_complete()) {
        segs[i].active = true;
        return Some(i);
    }
    // Every split is one more request; after the server has pushed back, stop adding them.
    if !ctx.accepts_ranges
        || ctx.throttle_noticed.load(Ordering::Relaxed)
        || std::time::Instant::now() < ctx.split_after
    {
        return None;
    }
    let (i, remaining) = segs
        .iter()
        .enumerate()
        .filter(|(_, s)| s.active && s.end != UNKNOWN)
        .map(|(i, s)| (i, (s.end + 1).saturating_sub(s.cursor)))
        .max_by_key(|(_, r)| *r)?;
    if remaining < ctx.min_segment * 2 {
        return None;
    }
    let mid = segs[i].cursor + remaining / 2;
    let old_end = segs[i].end;
    segs[i].end = mid - 1;
    let mut s = Segment::new(mid, old_end);
    s.active = true;
    segs.push(s);
    Some(segs.len() - 1)
}

async fn download_segment(ctx: &Ctx, idx: usize) -> Result<SegmentResult> {
    let mut attempts = 0u32;
    loop {
        let (pos, end, complete) = {
            let s = &ctx.shared.segments.lock().unwrap()[idx];
            (s.pos, s.end, s.is_complete())
        };
        if complete {
            return Ok(SegmentResult::Finished);
        }
        let err = match stream_range(ctx, idx, pos, end).await {
            // The first GET, or a server-imposed range size, may cover only a
            // prefix of this segment. Continue at the committed offset immediately.
            Ok(()) => {
                attempts = 0;
                continue;
            }
            Err(e) => e,
        };
        // Bytes received but not written are lost; roll the cursor back.
        {
            let mut segs = ctx.shared.segments.lock().unwrap();
            let s = &mut segs[idx];
            let lost = s.cursor - s.pos;
            s.cursor = s.pos;
            ctx.shared.downloaded.fetch_sub(lost, Ordering::Relaxed);
            if !ctx.accepts_ranges && !matches!(err, EngineError::Cancelled) {
                // Can't continue mid-file without range support: start this stream over.
                let wasted = s.pos - s.start;
                s.pos = s.start;
                s.cursor = s.start;
                ctx.shared.downloaded.fetch_sub(wasted, Ordering::Relaxed);
            }
        }
        let progressed = ctx.shared.segments.lock().unwrap()[idx].pos > pos;
        if progressed {
            attempts = 0;
        }
        if matches!(err, EngineError::Throttled(_)) && try_retire(ctx, idx) {
            return Ok(SegmentResult::Retired);
        }
        if matches!(err, EngineError::Cancelled) || !err.is_retryable() || attempts >= ctx.max_retries {
            return Err(err);
        }
        attempts += 1;
        ctx.shared.retries.fetch_add(1, Ordering::Relaxed);
        let backoff = match err {
            // Rate limiting clears quickly; long sleeps only waste time on the last connection.
            EngineError::Throttled(_) => Duration::from_millis((1000u64 << attempts.min(3)).min(8_000)),
            _ => Duration::from_millis((400u64 << attempts.min(7)).min(30_000)),
        };
        tracing::debug!(segment = idx, attempt = attempts, ?backoff, error = %err, "retrying");
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {}
            _ = ctx.cancel.cancelled() => return Err(EngineError::Cancelled),
        }
    }
}

async fn stream_range(ctx: &Ctx, idx: usize, pos: u64, end: u64) -> Result<()> {
    // Only the worker owning offset zero can take the probe body. It is never reused
    // on retry or as part of a range resumed at a different offset.
    let first = if pos == 0 { ctx.initial.lock().unwrap().take() } else { None };
    let resp = if let Some(first) = first {
        first
    } else {
        let mut req = ctx.client.get(&ctx.url).headers(ctx.headers.clone());
        if ctx.accepts_ranges {
            let range = if end == UNKNOWN { format!("bytes={pos}-") } else { format!("bytes={pos}-{end}") };
            req = req.header(header::RANGE, range);
            if let Some(tag) = ctx.etag.as_ref().or(ctx.last_modified.as_ref()) {
                req = req.header(header::IF_RANGE, tag);
            }
        }
        tokio::select! {
            r = tokio::time::timeout(ctx.stall, req.send()) => match r {
                Ok(r) => r?,
                Err(_) => return Err(EngineError::Stalled(ctx.stall.as_secs())),
            },
            _ = ctx.cancel.cancelled() => return Err(EngineError::Cancelled),
        }
    };
    let status = resp.status();
    if !status.is_success() {
        return Err(probe::status_error(status.as_u16()));
    }
    let response_end = if ctx.accepts_ranges {
        if status != StatusCode::PARTIAL_CONTENT {
            return Err(if ctx.etag.is_some() || ctx.last_modified.is_some() {
                EngineError::RemoteChanged
            } else {
                EngineError::BadRange
            });
        }
        let (start, last, total) = probe::response_range(resp.headers())?;
        if start != pos {
            return Err(EngineError::BadRange);
        }
        let differs = |name, expected: &Option<String>| {
            resp.headers()
                .get(name)
                .zip(expected.as_ref())
                .is_some_and(|(value, want)| value.as_bytes() != want.as_bytes())
        };
        if ctx.total != Some(total)
            || differs(header::ETAG, &ctx.etag)
            || differs(header::LAST_MODIFIED, &ctx.last_modified)
        {
            return Err(EngineError::RemoteChanged);
        }
        last
    } else {
        if status == StatusCode::PARTIAL_CONTENT {
            return Err(EngineError::BadRange);
        }
        if let (Some(t), Some(n)) = (ctx.total, resp.content_length()) {
            if t != n {
                return Err(EngineError::RemoteChanged);
            }
        }
        end
    };

    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::with_capacity(WRITE_BUF);
    let mut write_off = pos;
    loop {
        let next = tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => {
                flush(ctx, idx, &mut buf, &mut write_off).await?;
                return Err(EngineError::Cancelled);
            }
            r = tokio::time::timeout(ctx.stall, stream.next()) => r,
        };
        let chunk = match next {
            Err(_) => {
                flush(ctx, idx, &mut buf, &mut write_off).await?;
                return Err(EngineError::Stalled(ctx.stall.as_secs()));
            }
            Ok(None) => break,
            Ok(Some(Err(e))) => {
                flush(ctx, idx, &mut buf, &mut write_off).await?;
                return Err(e.into());
            }
            Ok(Some(Ok(c))) => c,
        };
        let (take, reached_end) = {
            let mut segs = ctx.shared.segments.lock().unwrap();
            let s = &mut segs[idx];
            let until = s.end.min(response_end);
            let allowed = if until == UNKNOWN { u64::MAX } else { (until + 1).saturating_sub(s.cursor) };
            let take = (chunk.len() as u64).min(allowed) as usize;
            s.cursor += take as u64;
            (take, until != UNKNOWN && s.cursor > until)
        };
        for l in &ctx.limiters {
            if l.rate() == 0 {
                continue;
            }
            tokio::select! {
                _ = l.acquire(take) => {}
                _ = ctx.cancel.cancelled() => {
                    // This chunk has a reserved offset but has not been accounted for.
                    ctx.shared.segments.lock().unwrap()[idx].cursor -= take as u64;
                    flush(ctx, idx, &mut buf, &mut write_off).await?;
                    return Err(EngineError::Cancelled);
                }
            }
        }
        buf.extend_from_slice(&chunk[..take]);
        ctx.shared.downloaded.fetch_add(take as u64, Ordering::Relaxed);
        if buf.len() >= WRITE_BUF || reached_end {
            flush(ctx, idx, &mut buf, &mut write_off).await?;
        }
        if reached_end {
            return Ok(()); // segment may have been shortened by a split; drop the rest
        }
    }
    flush(ctx, idx, &mut buf, &mut write_off).await?;
    let mut segs = ctx.shared.segments.lock().unwrap();
    let s = &mut segs[idx];
    if s.end == UNKNOWN {
        s.done = true;
        Ok(())
    } else if s.pos > s.end.min(response_end) {
        Ok(())
    } else {
        Err(EngineError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "connection closed before the segment finished",
        )))
    }
}

async fn flush(ctx: &Ctx, idx: usize, buf: &mut Vec<u8>, off: &mut u64) -> Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    // Hand the allocation back to the worker after writing. Buffer capacity, including
    // any growth needed for a chunk crossing the 512 KiB boundary, is reused.
    let mut data = std::mem::take(buf);
    let len = data.len() as u64;
    let (file, at) = (ctx.file.clone(), *off);
    *buf = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
        write_all_at(&file, &data, at)?;
        data.clear();
        Ok(data)
    })
    .await
    .expect("write task panicked")?;
    *off += len;
    ctx.shared.segments.lock().unwrap()[idx].pos = *off;
    Ok(())
}

pub fn sha256_file(path: &Path, cancel: &CancellationToken) -> Result<String> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

#[cfg(windows)]
fn set_sparse(f: &File) {
    // Sparse files let segments far into the file be written immediately, without NTFS
    // zero-filling everything before them (which would stall multi-GB downloads).
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    let mut ret = 0u32;
    unsafe {
        DeviceIoControl(
            f.as_raw_handle() as _,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut ret,
            std::ptr::null_mut(),
        );
    }
}

#[cfg(not(windows))]
fn set_sparse(_f: &File) {}

/// Decides how many connections to add from throughput samples (pure; unit-tested).
///
/// After each step it skips one sample (the new connections are still handshaking), then
/// compares the next sample with the speed before the step. Near-linear scaling doubles
/// the connections, a smaller gain adds 50%, and no gain re-measures; two samples in a row
/// without gain mean the line (or the server) is saturated, so growth stops. While
/// saturated it re-probes every ~10 s, because conditions change.
pub(crate) struct RampController {
    last_bytes: u64,
    /// Speed before the last step, and the connection count it was measured with.
    base: f64,
    base_conns: usize,
    stale: u32,
    warmup: bool,
    saturated_for: Option<f64>,
}

impl RampController {
    pub(crate) fn new(bytes: u64) -> Self {
        Self { last_bytes: bytes, base: 0.0, base_conns: 0, stale: 0, warmup: true, saturated_for: None }
    }

    /// Feed the downloaded-byte counter; returns how many connections to add now.
    pub(crate) fn on_sample(&mut self, bytes: u64, secs: f64, current: usize) -> usize {
        let speed = bytes.saturating_sub(self.last_bytes) as f64 / secs.max(1e-3);
        self.last_bytes = bytes;
        let half = (current / 2).max(2);
        if self.warmup {
            self.warmup = false;
            return 0;
        }
        if let Some(n) = self.saturated_for.as_mut() {
            *n += secs;
            if *n < REPROBE_SECS {
                return 0;
            }
            self.saturated_for = None;
            self.stale = PLATEAU_STEPS - 1; // one miss re-saturates
            return self.step(speed, current, half);
        }
        if speed <= 0.0 {
            return 0;
        }
        if self.base_conns == 0 {
            return self.step(speed, current, half); // first measurement: baseline
        }
        let ratio = speed / self.base.max(1.0);
        if ratio >= GAIN_THRESHOLD {
            let added = current.saturating_sub(self.base_conns).max(1) as f64 / self.base_conns as f64;
            let efficiency = (ratio - 1.0) / added;
            let add = if efficiency >= LINEAR_EFFICIENCY { current } else { half };
            self.stale = 0;
            return self.step(speed, current, add);
        }
        // No gain: measure again before deciding (a single window can be noisy).
        self.stale += 1;
        if self.stale >= PLATEAU_STEPS {
            self.saturated_for = Some(0.0);
        }
        0
    }

    fn step(&mut self, speed: f64, current: usize, add: usize) -> usize {
        self.base = speed;
        self.base_conns = current;
        self.warmup = true;
        add
    }
}

#[cfg(test)]
mod tests {
    /// Drive the controller with a speed model `f(connections) -> bytes/s`.
    fn simulate(f: impl Fn(usize) -> f64, max: usize, samples: usize) -> Vec<usize> {
        let mut ctl = RampController::new(0);
        let (mut conns, mut bytes, mut trace) = (4usize, 0u64, vec![]);
        for _ in 0..samples {
            bytes += f(conns) as u64;
            conns = (conns + ctl.on_sample(bytes, 1.0, conns)).min(max);
            trace.push(conns);
        }
        trace
    }

    #[test]
    fn ramp_grows_while_per_connection_capped() {
        // 1 MB/s per connection, line of 100 MB/s: should climb to the cap.
        let t = simulate(|c| c as f64 * 1e6, 32, 20);
        assert_eq!(*t.last().unwrap(), 32, "{t:?}");
    }

    #[test]
    fn ramp_stops_when_line_saturated() {
        // Line saturates at 6 MB/s; one connection already fills it.
        let t = simulate(|_| 6e6, 32, 12);
        assert!(*t.last().unwrap() <= 6, "should stop after one probe step: {t:?}");
    }

    #[test]
    fn ramp_stops_at_line_capacity() {
        // 1 MB/s per connection, line of 10 MB/s: stops shortly after 10 connections.
        let t = simulate(|c| (c as f64 * 1e6).min(10e6), 64, 14);
        let last = *t.last().unwrap();
        assert!((10..=20).contains(&last), "{t:?}");
    }

    #[test]
    fn ramp_reprobes_after_saturation() {
        let mut ctl = RampController::new(0);
        let mut b = 0;
        let mut added = 0;
        for _ in 0..60 {
            b += 5_000_000;
            added += ctl.on_sample(b, 1.0, 4);
        }
        assert!(added > 4, "a later re-probe should add connections again, added {added}");
    }

    use super::*;

    #[test]
    fn plans_even_segments() {
        let s = plan_segments(Some(10 * 1024 * 1024), true, 4, 1024 * 1024);
        assert_eq!(s.len(), 4);
        assert_eq!(s[0].start, 0);
        assert_eq!(s.last().unwrap().end, 10 * 1024 * 1024 - 1);
        let covered: u64 = s.iter().map(|x| x.len().unwrap()).sum();
        assert_eq!(covered, 10 * 1024 * 1024);
        for w in s.windows(2) {
            assert_eq!(w[0].end + 1, w[1].start);
        }
    }

    #[test]
    fn small_files_single_segment() {
        assert_eq!(plan_segments(Some(1000), true, 8, 1024 * 1024).len(), 1);
        assert_eq!(plan_segments(Some(0), true, 8, 1024).len(), 0);
        assert_eq!(plan_segments(None, false, 8, 1024)[0].end, UNKNOWN);
    }
}
