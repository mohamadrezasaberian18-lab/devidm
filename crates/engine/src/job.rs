//! One download: probe → plan segments → parallel ranged workers with dynamic splitting
//! → crash-safe checkpoints → size/hash verification → atomic finalisation.

use crate::error::{EngineError, Result};
use crate::fsutil::{self, meta_path_for, part_path_for, sanitize_filename, unique_path, write_all_at};
use crate::limiter::RateLimiter;
use crate::probe::{self, parse_content_range_start, parse_content_range_total, ProbeInfo};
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
const INITIAL_CONNECTIONS: usize = 4;
/// How often the connection controller samples aggregate throughput.
const SAMPLE_EVERY: Duration = Duration::from_millis(500);
/// Speed must rise by this factor after adding connections to count as an improvement.
const GAIN_THRESHOLD: f64 = 1.10;
/// Consecutive non-improving steps before the link is treated as saturated.
const PLATEAU_STEPS: u32 = 2;
/// While saturated, probe again with more connections after this many samples.
const REPROBE_AFTER: u32 = 20;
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
            connections: 16,
            headers: Vec::new(),
            expected_sha256: None,
            compute_sha256: false,
            max_retries: 10,
            min_segment: 1024 * 1024,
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
        (self.end != UNKNOWN).then(|| self.end + 1 - self.start)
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
    fn still_valid_for(&self, info: &ProbeInfo) -> bool {
        let same = |a: &Option<String>, b: &Option<String>| match (a, b) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        self.accepts_ranges
            && info.accepts_ranges
            && self.total.is_some()
            && self.total == info.total
            && same(&self.etag, &info.etag)
            && same(&self.last_modified, &info.last_modified)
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
    let info = loop {
        let r = tokio::select! {
            r = probe::probe(client, &url, &cfg.headers) => r,
            _ = cancel.cancelled() => return Err(EngineError::Cancelled),
        };
        match r {
            Ok(i) => break i,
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

    let mut checkpoint = None;
    let final_path = match resume_path {
        Some(p) => {
            let meta = meta_path_for(&p);
            match Checkpoint::load(&meta) {
                Some(cp) if part_path_for(&p).exists() && cp.still_valid_for(&info) => checkpoint = Some(cp),
                Some(_) => shared.notice("Server file changed or does not support resuming; restarting from the beginning."),
                None if part_path_for(&p).exists() => shared.notice("No valid checkpoint found; restarting from the beginning."),
                None => {}
            }
            p
        }
        None => {
            tokio::fs::create_dir_all(&cfg.dir).await?;
            let name = cfg.file_name.as_deref().map(sanitize_filename).unwrap_or_else(|| info.filename.clone());
            unique_path(&cfg.dir, &name)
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
        let part = part.clone();
        let total = info.total;
        tokio::task::spawn_blocking(move || -> std::io::Result<File> {
            let f = std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(fresh).open(&part)?;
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
        None => plan_segments(info.total, info.accepts_ranges, cfg.connections.clamp(1, INITIAL_CONNECTIONS), cfg.min_segment),
    };
    let already: u64 = segments.iter().map(|s| s.pos - s.start).sum();
    shared.downloaded.store(already, Ordering::Relaxed);
    shared.total.store(info.total.unwrap_or(UNKNOWN), Ordering::Relaxed);
    *shared.segments.lock().unwrap() = segments;

    let workers = if info.accepts_ranges { cfg.connections.clamp(1, 64) } else { 1 };
    let job_cancel = cancel.child_token();
    let ctx = Arc::new(Ctx {
        client: client.clone(),
        url: info.final_url.clone(),
        headers: probe::headers_for_final(&url, &info.final_url, &cfg.headers),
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
        let (shared, file, meta, tpl, stop) = (shared.clone(), file.clone(), meta.clone(), cp_template.clone(), job_cancel.clone());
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
    while spawned < workers.min(INITIAL_CONNECTIONS) {
        spawn_worker(&mut set);
        spawned += 1;
    }
    let mut ctl = RampController::new(shared.downloaded.load(Ordering::Relaxed));
    let mut sample = tokio::time::interval(SAMPLE_EVERY);
    sample.tick().await;
    let mut failure: Option<EngineError> = None;
    loop {
        let res = tokio::select! {
            r = set.join_next() => match r { Some(r) => r, None => break },
            _ = sample.tick(), if spawned < workers => {
                let can_grow = !ctx.throttle_noticed.load(Ordering::Relaxed) && !job_cancel.is_cancelled() && has_spare_work(&ctx);
                let add = ctl.on_sample(shared.downloaded.load(Ordering::Relaxed), SAMPLE_EVERY.as_secs_f64(), spawned);
                if can_grow && add > 0 {
                    for _ in 0..add.min(workers - spawned) {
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
        // Keep the part file + checkpoint so the next run resumes.
        save_checkpoint(&shared, &file, &meta, &cp_template).await?;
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
        return Err(EngineError::SizeMismatch { expected: size, actual: received.min(on_disk) });
    }
    {
        let f = file.clone();
        tokio::task::spawn_blocking(move || f.sync_all()).await.expect("join")?;
    }
    drop(file);

    let want_hash = cfg.expected_sha256.as_ref().map(|h| h.trim().to_ascii_lowercase());
    let mut sha = None;
    let mut verified = false;
    if want_hash.is_some() || cfg.compute_sha256 {
        let p = part.clone();
        let c = cancel.clone();
        let digest = tokio::task::spawn_blocking(move || sha256_file(&p, &c)).await.expect("join")?;
        if let Some(want) = &want_hash {
            if *want != digest {
                shared.set_phase(Phase::Idle);
                return Err(EngineError::ChecksumMismatch { expected: want.clone(), actual: digest });
            }
            verified = true;
        }
        sha = Some(digest);
    }

    // ---- finalisation ----
    shared.set_phase(Phase::Finalizing);
    let mut dest = final_path.clone();
    if dest.exists() {
        let dir = dest.parent().map(Path::to_path_buf).unwrap_or_default();
        let name = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        dest = unique_path(&dir, &name);
    }
    tokio::fs::rename(&part, &dest).await?;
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

async fn worker(ctx: Arc<Ctx>) -> Result<()> {
    loop {
        if ctx.cancel.is_cancelled() {
            ctx.live_workers.fetch_sub(1, Ordering::Relaxed);
            return Err(EngineError::Cancelled);
        }
        let Some(idx) = claim(&ctx) else {
            ctx.live_workers.fetch_sub(1, Ordering::Relaxed);
            return Ok(());
        };
        let now = ctx.shared.active_connections.fetch_add(1, Ordering::Relaxed) + 1;
        ctx.shared.peak_connections.fetch_max(now, Ordering::Relaxed);
        let r = download_segment(&ctx, idx).await;
        ctx.shared.active_connections.fetch_sub(1, Ordering::Relaxed);
        ctx.shared.segments.lock().unwrap()[idx].active = false;
        match r {
            // Retired by the server's connection limit: the segment is released for the
            // surviving connections (live_workers was already decremented).
            Err(EngineError::Throttled(_)) => return Ok(()),
            Err(e) => {
                ctx.live_workers.fetch_sub(1, Ordering::Relaxed);
                return Err(e);
            }
            Ok(()) => {}
        }
    }
}

/// Called when the server answered 429/503. Returns true if this worker should retire.
fn try_retire(ctx: &Ctx) -> bool {
    let retired = ctx
        .live_workers
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n > 1).then(|| n - 1))
        .is_ok();
    if retired && !ctx.throttle_noticed.swap(true, Ordering::Relaxed) {
        ctx.shared.notice("The server limits parallel connections; Devidm reduced the number of connections automatically.");
    }
    retired
}

/// Is there work a new connection could take (an idle segment or a splittable one)?
fn has_spare_work(ctx: &Ctx) -> bool {
    let segs = ctx.shared.segments.lock().unwrap();
    segs.iter().any(|s| !s.active && !s.is_complete())
        || (ctx.accepts_ranges
            && segs.iter().any(|s| s.active && s.end != UNKNOWN && (s.end + 1).saturating_sub(s.cursor) >= ctx.min_segment * 2))
}

/// Take an idle unfinished segment, or split the largest in-flight one (work stealing).
fn claim(ctx: &Ctx) -> Option<usize> {
    let mut segs = ctx.shared.segments.lock().unwrap();
    if let Some(i) = segs.iter().position(|s| !s.active && !s.is_complete()) {
        segs[i].active = true;
        return Some(i);
    }
    // Every split is one more request; after the server has pushed back, stop adding them.
    if !ctx.accepts_ranges || ctx.throttle_noticed.load(Ordering::Relaxed) {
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

async fn download_segment(ctx: &Ctx, idx: usize) -> Result<()> {
    let mut attempts = 0u32;
    loop {
        let (pos, end, complete) = {
            let s = &ctx.shared.segments.lock().unwrap()[idx];
            (s.pos, s.end, s.is_complete())
        };
        if complete {
            return Ok(());
        }
        let err = match stream_range(ctx, idx, pos, end).await {
            Ok(()) => return Ok(()),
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
        if matches!(err, EngineError::Throttled(_)) && try_retire(ctx) {
            return Err(err);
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
    let mut req = ctx.client.get(&ctx.url).headers(ctx.headers.clone());
    if ctx.accepts_ranges {
        let range = if end == UNKNOWN { format!("bytes={pos}-") } else { format!("bytes={pos}-{end}") };
        req = req.header(header::RANGE, range);
    }
    let resp = tokio::select! {
        r = tokio::time::timeout(ctx.stall, req.send()) => match r {
            Ok(r) => r?,
            Err(_) => return Err(EngineError::Stalled(ctx.stall.as_secs())),
        },
        _ = ctx.cancel.cancelled() => return Err(EngineError::Cancelled),
    };
    let status = resp.status();
    if ctx.accepts_ranges {
        if status != StatusCode::PARTIAL_CONTENT {
            if !status.is_success() {
                return Err(probe::status_error(status.as_u16()));
            }
            // 200 to a range request: server stopped honouring ranges.
            return Err(EngineError::BadRange);
        }
        let cr = resp.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()).unwrap_or("");
        if parse_content_range_start(cr) != Some(pos) {
            return Err(EngineError::BadRange);
        }
        if let (Some(t), Some(expect)) = (parse_content_range_total(cr), ctx.total) {
            if t != expect {
                return Err(EngineError::RemoteChanged);
            }
        }
    } else if !status.is_success() {
        return Err(probe::status_error(status.as_u16()));
    }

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
            let allowed = if s.end == UNKNOWN { u64::MAX } else { (s.end + 1).saturating_sub(s.cursor) };
            let take = (chunk.len() as u64).min(allowed) as usize;
            s.cursor += take as u64;
            (take, s.end != UNKNOWN && s.cursor > s.end)
        };
        for l in &ctx.limiters {
            l.acquire(take).await;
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
    } else if s.pos > s.end {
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
    let data = std::mem::replace(buf, Vec::with_capacity(WRITE_BUF));
    let len = data.len() as u64;
    let (file, at) = (ctx.file.clone(), *off);
    tokio::task::spawn_blocking(move || write_all_at(&file, &data, at)).await.expect("write task panicked")?;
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
    saturated_for: Option<u32>,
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
            *n += 1;
            if *n < REPROBE_AFTER {
                return 0;
            }
            self.saturated_for = None;
            self.stale = PLATEAU_STEPS - 1; // one miss re-saturates
            return self.step(speed, current, half);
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
            self.saturated_for = Some(0);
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
