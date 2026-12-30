//! Download queue: scheduling, pause/resume, persistence, crash recovery, speed sampling.

use crate::category::category_for;
use crate::error::EngineError;
use crate::fsutil::{atomic_write, sanitize_filename};
use crate::hf;
use crate::job::{self, JobConfig, JobShared, Phase, Segment};
use crate::limiter::RateLimiter;
use crate::media::{self, MediaSpec, SignIn, Tools};
use crate::probe::{parse_url, ProbeInfo};
use crate::{build_client, ClientOptions};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub download_dir: PathBuf,
    pub organize_by_category: bool,
    pub max_concurrent: usize,
    pub connections_per_download: usize,
    /// Global limit in KiB/s, 0 = unlimited.
    pub speed_limit_kbps: u64,
    pub max_retries: u32,
    pub compute_sha256: bool,
    /// Resume interrupted downloads when the app starts (crash / reboot recovery).
    pub auto_resume: bool,
    pub user_agent: String,
    pub proxy: Option<String>,
    pub ipv4_only: bool,
    pub stall_timeout_secs: u64,
    /// Video sites: use the user's own sign-in (from a browser or a cookies file). Off by default.
    pub media_sign_in: SignIn,
}

/// Downloads queued by an AI assistant through the MCP server carry this source. They never use
/// the user's video sign-in: an assistant must not be able to make signed-in requests to sites.
pub const ASSISTANT_SOURCE: &str = "mcp";

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            organize_by_category: true,
            max_concurrent: 6,
            connections_per_download: job::DEFAULT_CONNECTIONS,
            speed_limit_kbps: 0,
            max_retries: 10,
            compute_sha256: false,
            auto_resume: true,
            user_agent: ClientOptions::default().user_agent,
            proxy: None,
            ipv4_only: false,
            stall_timeout_secs: 30,
            media_sign_in: SignIn::Off,
        }
    }
}

fn default_download_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| PathBuf::from(h).join("Downloads").join("Devidm"))
        .unwrap_or_else(|| PathBuf::from("Downloads"))
}

impl Settings {
    fn normalize(&mut self) {
        self.max_concurrent = self.max_concurrent.clamp(1, 32);
        self.connections_per_download = self.connections_per_download.clamp(1, 32);
        self.stall_timeout_secs = self.stall_timeout_secs.clamp(5, 600);
    }

    fn client_options(&self) -> ClientOptions {
        ClientOptions {
            user_agent: self.user_agent.clone(),
            proxy: self.proxy.clone(),
            ipv4_only: self.ipv4_only,
            ..Default::default()
        }
    }

    /// The video sign-in a request from `source` may use.
    fn sign_in_for(&self, source: Option<&str>) -> SignIn {
        if source == Some(ASSISTANT_SOURCE) {
            SignIn::Off
        } else {
            self.media_sign_in.clone()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Downloading,
    Paused,
    Completed,
    Failed,
}

/// Group metadata is part of each record, so interrupted jobs keep their group on restart.
/// Names are labels only. They are never used as filesystem paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadGroup {
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum GroupTarget {
    Existing { id: u64 },
    New { name: String },
}

#[derive(Debug, Serialize)]
pub struct BatchResult {
    pub ids: Vec<u64>,
    /// IDs of unfinished downloads matched in the queue or earlier in this batch.
    pub skipped: Vec<u64>,
    /// Zero-based input positions, in the same order as `skipped`.
    pub skipped_indices: Vec<usize>,
    pub group: Option<DownloadGroup>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskAction {
    Pause,
    Resume,
    Retry,
    Remove,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<DownloadGroup>,
    pub id: u64,
    pub url: String,
    pub dir: PathBuf,
    pub file_name: Option<String>,
    /// Final path chosen on first start; part/meta files live next to it.
    pub path: Option<PathBuf>,
    pub status: TaskStatus,
    pub total: Option<u64>,
    pub downloaded: u64,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub created_at: u64,
    pub completed_at: Option<u64>,
    pub category: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub expected_sha256: Option<String>,
    pub sha256: Option<String>,
    #[serde(default)]
    pub checksum_verified: bool,
    pub connections: Option<usize>,
    pub speed_limit_kbps: Option<u64>,
    #[serde(default)]
    pub resumable: Option<bool>,
    #[serde(default)]
    pub source: Option<String>,
    /// Present for video/audio downloads handled by yt-dlp. Absent in older history files.
    #[serde(default)]
    pub media: Option<MediaSpec>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AddRequest {
    /// Download as media (yt-dlp) instead of a plain file.
    pub media: Option<MediaSpec>,
    pub url: String,
    pub dir: Option<PathBuf>,
    pub file_name: Option<String>,
    pub headers: Vec<(String, String)>,
    pub expected_sha256: Option<String>,
    pub connections: Option<usize>,
    pub start_paused: bool,
    /// "browser", "clipboard", "manual"…
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskView {
    pub id: u64,
    pub group: Option<DownloadGroup>,
    pub url: String,
    pub host: String,
    pub name: String,
    pub path: Option<PathBuf>,
    pub dir: PathBuf,
    pub status: TaskStatus,
    pub phase: Phase,
    pub total: Option<u64>,
    pub downloaded: u64,
    /// bytes/second, smoothed
    pub speed: u64,
    pub eta_secs: Option<u64>,
    pub connections: u32,
    pub retries: u32,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub category: String,
    pub created_at: u64,
    pub completed_at: Option<u64>,
    pub sha256: Option<String>,
    pub checksum_verified: bool,
    pub resumable: Option<bool>,
    pub executable: bool,
    /// A video/audio download handled by yt-dlp.
    pub media: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskDetail {
    pub task: TaskView,
    pub segments: Vec<Segment>,
    pub probe: Option<ProbeInfo>,
    pub notices: Vec<String>,
    pub speed_limit_kbps: Option<u64>,
    pub connection_limit: usize,
    /// Most simultaneous connections the adaptive controller opened in this run.
    pub peak_connections: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// Periodic progress for active tasks plus aggregate speed.
    Tick {
        tasks: Vec<TaskView>,
        total_speed: u64,
    },
    Changed {
        task: TaskView,
    },
    Batch {
        tasks: Vec<TaskView>,
        removed: Vec<u64>,
    },
    Snapshot {
        tasks: Vec<TaskView>,
    },
    Removed {
        id: u64,
    },
    Completed {
        task: TaskView,
    },
    Failed {
        task: TaskView,
    },
    /// Nothing queued or downloading any more (used for after-completion actions).
    QueueIdle {
        completed: bool,
    },
}

struct Entry {
    rec: TaskRecord,
    shared: Arc<JobShared>,
    cancel: Option<CancellationToken>,
    stopped: CancellationToken,
    restart: bool,
    limiter: Arc<RateLimiter>,
    speed: f64,
    last_sample: Option<(Instant, u64)>,
}

struct State {
    tasks: BTreeMap<u64, Entry>,
    next_id: u64,
    dirty: bool,
    was_busy: bool,
    shutting_down: bool,
    next_group_id: u64,
    completed_cleanly: bool,
}

struct Inner {
    data_dir: PathBuf,
    state: Mutex<State>,
    settings: RwLock<Settings>,
    client: RwLock<reqwest::Client>,
    global: Arc<RateLimiter>,
    events: broadcast::Sender<Event>,
    persist_requested: tokio::sync::mpsc::Sender<()>,
    writer: Mutex<()>,
}

#[derive(Clone)]
pub struct Manager {
    inner: Arc<Inner>,
}

#[derive(Serialize, Deserialize)]
struct Store {
    next_id: u64,
    #[serde(default)]
    next_group_id: u64,
    tasks: Vec<TaskRecord>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl Entry {
    fn from_record(rec: TaskRecord) -> Self {
        let shared = JobShared::new();
        shared.downloaded.store(rec.downloaded, Ordering::Relaxed);
        if let Some(t) = rec.total {
            shared.total.store(t, Ordering::Relaxed);
        }
        let limiter = Arc::new(RateLimiter::new(rec.speed_limit_kbps.unwrap_or(0).saturating_mul(1024)));
        Self {
            rec,
            shared,
            cancel: None,
            stopped: CancellationToken::new(),
            restart: false,
            limiter,
            speed: 0.0,
            last_sample: None,
        }
    }
}

/// Split the adaptive growth budget across downloads from one host. A file
/// with a lower user setting leaves its unused share for larger transfers.
/// Do not interrupt existing requests if another file joins mid-transfer.
fn share_connections(st: &State, per_file: usize) {
    let mut sites: HashMap<String, Vec<(usize, &JobShared)>> = HashMap::new();
    for e in st.tasks.values().filter(|e| e.cancel.is_some() && e.rec.media.is_none()) {
        let host = url::Url::parse(&e.rec.url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
        let desired = e.rec.connections.unwrap_or(per_file).clamp(1, job::DEFAULT_CONNECTIONS);
        sites.entry(host).or_default().push((desired, &e.shared));
    }
    for jobs in sites.values_mut() {
        assign_worker_shares(jobs);
    }
}

fn assign_worker_shares(jobs: &mut [(usize, &JobShared)]) {
    jobs.sort_by_key(|(desired, _)| *desired);
    let mut remaining = job::DEFAULT_CONNECTIONS;
    for (i, &(desired, shared)) in jobs.iter().enumerate() {
        let share = desired.min(remaining / (jobs.len() - i)).max(1);
        shared.set_worker_share(share);
        remaining = remaining.saturating_sub(share);
    }
}

fn unfinished(status: TaskStatus) -> bool {
    matches!(status, TaskStatus::Queued | TaskStatus::Downloading | TaskStatus::Paused)
}

fn group_name(name: &str) -> crate::Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err(EngineError::InvalidRequest("Use 1–80 characters for a group name.".into()));
    }
    Ok(name.to_owned())
}

fn resolve_group(st: &mut State, target: Option<GroupTarget>) -> crate::Result<Option<DownloadGroup>> {
    match target {
        None => Ok(None),
        Some(GroupTarget::New { name }) => {
            let name = group_name(&name)?;
            let id = st.next_group_id;
            st.next_group_id += 1;
            Ok(Some(DownloadGroup { id, name }))
        }
        Some(GroupTarget::Existing { id }) => st
            .tasks
            .values()
            .filter_map(|e| e.rec.group.as_ref())
            .find(|g| g.id == id)
            .cloned()
            .map(Some)
            .ok_or_else(|| EngineError::InvalidRequest("This group no longer exists.".into())),
    }
}

fn prepare_download(req: AddRequest, settings: &Settings) -> crate::Result<(TaskRecord, String)> {
    let mut url = parse_url(&req.url)?;
    if let Some(m) = &req.media {
        m.validate().map_err(EngineError::Media)?;
    }
    let expected_sha256 = req.expected_sha256.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    if let Some(hash) = &expected_sha256 {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(EngineError::InvalidRequest("SHA-256 must contain exactly 64 hexadecimal characters.".into()));
        }
    }
    let guess = req.file_name.clone().or_else(|| crate::probe::filename_from_url(&url)).unwrap_or_default();
    let category = match &req.media {
        Some(m) if m.audio_only.is_some() => "Music".to_string(),
        Some(_) => "Video".to_string(),
        None => category_for(&guess).to_string(),
    };
    let dir = req.dir.unwrap_or_else(|| {
        if settings.organize_by_category {
            settings.download_dir.join(&category)
        } else {
            settings.download_dir.clone()
        }
    });
    let rec = TaskRecord {
        id: 0,
        group: None,
        url: url.to_string(),
        dir,
        file_name: req.file_name.as_deref().map(sanitize_filename),
        path: None,
        status: if req.start_paused { TaskStatus::Paused } else { TaskStatus::Queued },
        total: None,
        downloaded: 0,
        error: None,
        error_code: None,
        created_at: now(),
        completed_at: None,
        category,
        headers: req.headers,
        expected_sha256,
        sha256: None,
        checksum_verified: false,
        connections: req.connections.map(|n| n.clamp(1, 32)),
        speed_limit_kbps: None,
        resumable: None,
        source: req.source,
        media: req.media,
    };
    url.set_fragment(None);
    Ok((rec, url.to_string()))
}

impl Manager {
    /// Load settings and history from `data_dir` and start the scheduler.
    /// Must be called inside a Tokio runtime.
    pub fn open(data_dir: impl Into<PathBuf>) -> crate::Result<Self> {
        let data_dir = data_dir.into();
        std::fs::create_dir_all(&data_dir)?;
        let mut settings: Settings = std::fs::read(data_dir.join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        settings.normalize();
        let store: Store = std::fs::read(data_dir.join("tasks.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Store { next_id: 1, next_group_id: 1, tasks: Vec::new() });

        let mut tasks = BTreeMap::new();
        let mut next_group_id = store.next_group_id.max(1);
        let mut cleaned_history = false;
        for mut rec in store.tasks {
            if rec.status == TaskStatus::Completed && !rec.headers.is_empty() {
                rec.headers.clear();
                cleaned_history = true;
            }
            if let Some(g) = &rec.group {
                next_group_id = next_group_id.max(g.id.saturating_add(1));
            }
            if matches!(rec.status, TaskStatus::Downloading | TaskStatus::Queued) {
                // Interrupted by a crash, shutdown or reboot.
                rec.status = if settings.auto_resume { TaskStatus::Queued } else { TaskStatus::Paused };
            }
            tasks.insert(rec.id, Entry::from_record(rec));
        }
        let next_id = store.next_id.max(tasks.keys().last().map(|k| k + 1).unwrap_or(1));

        let client = build_client(&settings.client_options())?;
        let (events, _) = broadcast::channel(256);
        let (persist_requested, requests) = tokio::sync::mpsc::channel(1);
        let global = Arc::new(RateLimiter::new(settings.speed_limit_kbps.saturating_mul(1024)));
        let m = Manager {
            inner: Arc::new(Inner {
                data_dir,
                state: Mutex::new(State {
                    tasks,
                    next_id,
                    dirty: cleaned_history,
                    was_busy: false,
                    next_group_id,
                    shutting_down: false,
                    completed_cleanly: true,
                }),
                settings: RwLock::new(settings),
                client: RwLock::new(client),
                global,
                events,
                persist_requested,
                writer: Mutex::new(()),
            }),
        };
        m.spawn_writer(requests);
        m.spawn_ticker();
        m.pump();
        Ok(m)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    pub fn settings(&self) -> Settings {
        self.inner.settings.read().unwrap().clone()
    }

    pub fn set_settings(&self, mut s: Settings) -> crate::Result<()> {
        s.normalize();
        s.media_sign_in.validate().map_err(EngineError::Media)?;
        media::Proxy::from_setting(s.proxy.as_deref()).map_err(EngineError::Media)?;
        let client = build_client(&s.client_options())?;
        let bytes = serde_json::to_vec_pretty(&s).expect("serialize settings");
        {
            let mut current = self.inner.settings.write().unwrap();
            atomic_write(&self.inner.data_dir.join("settings.json"), &bytes)?;
            *self.inner.client.write().unwrap() = client;
            self.inner.global.set_rate(s.speed_limit_kbps.saturating_mul(1024));
            *current = s;
        }
        self.pump();
        Ok(())
    }

    pub fn add(&self, req: AddRequest) -> crate::Result<u64> {
        // Preserve the single-file API for callers deliberately saving a second copy.
        Ok(self.enqueue(vec![req], None, false)?.ids[0])
    }

    /// Validate the entire selection before changing the queue. Check for duplicates and
    /// assign IDs while holding one lock, even if a browser sends a link at the same time.
    pub fn add_batch(&self, requests: Vec<AddRequest>, group: Option<GroupTarget>) -> crate::Result<BatchResult> {
        self.enqueue(requests, group, true)
    }

    fn enqueue(
        &self,
        requests: Vec<AddRequest>,
        group: Option<GroupTarget>,
        dedup: bool,
    ) -> crate::Result<BatchResult> {
        if requests.is_empty() {
            return Err(EngineError::InvalidRequest("Choose at least one download.".into()));
        }
        let settings = self.settings();
        let prepared =
            requests.into_iter().map(|req| prepare_download(req, &settings)).collect::<crate::Result<Vec<_>>>()?;
        let mut st = self.inner.state.lock().unwrap();
        let mut matches = HashMap::new();
        if dedup {
            for e in st.tasks.values().filter(|e| unfinished(e.rec.status)) {
                if let Some(key) = normalize_url(&e.rec.url) {
                    matches.insert(key, e.rec.id);
                }
            }
        }
        let mut records = Vec::with_capacity(prepared.len());
        let mut skipped = Vec::new();
        let mut skipped_indices = Vec::new();
        let mut next = st.next_id;
        for (index, (mut rec, key)) in prepared.into_iter().enumerate() {
            if dedup {
                if let Some(&id) = matches.get(&key) {
                    skipped.push(id);
                    skipped_indices.push(index);
                    continue;
                }
                matches.insert(key, next);
            }
            rec.id = next;
            next += 1;
            records.push(rec);
        }
        if records.is_empty() {
            return Ok(BatchResult { ids: vec![], skipped, skipped_indices, group: None });
        }
        let group = resolve_group(&mut st, group)?;
        let mut ids = Vec::with_capacity(records.len());
        let mut tasks = Vec::with_capacity(records.len());
        for mut rec in records {
            rec.group = group.clone();
            ids.push(rec.id);
            let e = Entry::from_record(rec);
            tasks.push(view(&e));
            st.tasks.insert(e.rec.id, e);
        }
        st.next_id = next;
        st.dirty = true;
        self.emit_changes(tasks, vec![]);
        drop(st);
        self.persist();
        self.pump();
        Ok(BatchResult { ids, skipped, skipped_indices, group })
    }

    fn emit_changes(&self, mut tasks: Vec<TaskView>, removed: Vec<u64>) {
        let event = match (tasks.len(), removed.len()) {
            (0, 0) => return,
            (1, 0) => Event::Changed { task: tasks.pop().unwrap() },
            (0, 1) => Event::Removed { id: removed[0] },
            _ => Event::Batch { tasks, removed },
        };
        let _ = self.inner.events.send(event);
    }

    /// Assign files to a new or existing group, or detach them without touching their data.
    pub fn group_tasks(&self, ids: &[u64], group: Option<GroupTarget>) -> crate::Result<()> {
        let mut st = self.inner.state.lock().unwrap();
        if ids.is_empty() || ids.iter().any(|id| !st.tasks.contains_key(id)) {
            return Err(EngineError::InvalidRequest("Select downloads that are still in the queue.".into()));
        }
        let group = resolve_group(&mut st, group)?;
        let mut changed = Vec::new();
        for id in ids {
            let e = st.tasks.get_mut(id).unwrap();
            if e.rec.group != group {
                e.rec.group = group.clone();
                changed.push(view(e));
            }
        }
        st.dirty = true;
        self.emit_changes(changed, vec![]);
        drop(st);
        self.persist();
        Ok(())
    }

    pub fn rename_group(&self, id: u64, name: String) -> crate::Result<()> {
        let name = group_name(&name)?;
        let mut st = self.inner.state.lock().unwrap();
        let mut changed = Vec::new();
        for e in st.tasks.values_mut() {
            if let Some(g) = e.rec.group.as_mut().filter(|g| g.id == id) {
                g.name.clone_from(&name);
                changed.push(view(e));
            }
        }
        if changed.is_empty() {
            return Err(EngineError::InvalidRequest("This group no longer exists.".into()));
        }
        st.dirty = true;
        self.emit_changes(changed, vec![]);
        drop(st);
        self.persist();
        Ok(())
    }

    /// An unfinished download of the same address (queued, running or paused), if any.
    /// Fragments (`#…`) are ignored; everything else must match. Completed and failed
    /// downloads are not duplicates: downloading a file again, or retrying, is legitimate.
    pub fn find_duplicate(&self, url: &str) -> Option<TaskView> {
        let key = normalize_url(url)?;
        let st = self.inner.state.lock().unwrap();
        st.tasks
            .values()
            .rev()
            .filter(|e| matches!(e.rec.status, TaskStatus::Queued | TaskStatus::Downloading | TaskStatus::Paused))
            .find(|e| normalize_url(&e.rec.url).as_deref() == Some(key.as_str()))
            .map(view)
    }

    pub fn list(&self) -> Vec<TaskView> {
        let st = self.inner.state.lock().unwrap();
        st.tasks.values().rev().map(view).collect()
    }

    pub fn task(&self, id: u64) -> Option<TaskView> {
        self.inner.state.lock().unwrap().tasks.get(&id).map(view)
    }

    pub fn detail(&self, id: u64) -> Option<TaskDetail> {
        let default_conns = self.settings().connections_per_download;
        let st = self.inner.state.lock().unwrap();
        let e = st.tasks.get(&id)?;
        let detail = TaskDetail {
            task: view(e),
            segments: e.shared.segments.lock().unwrap().clone(),
            probe: e.shared.info.lock().unwrap().clone(),
            notices: e.shared.notices.lock().unwrap().clone(),
            speed_limit_kbps: e.rec.speed_limit_kbps,
            connection_limit: e.rec.connections.unwrap_or(default_conns),
            peak_connections: e.shared.peak_connections.load(Ordering::Relaxed),
        };
        Some(detail)
    }

    pub fn pause(&self, id: u64) {
        self.manage_tasks(&[id], TaskAction::Pause);
    }

    pub fn resume(&self, id: u64) {
        self.manage_tasks(&[id], TaskAction::Resume);
    }

    pub fn pause_all(&self) {
        self.transition(None, TaskAction::Pause);
    }

    pub fn resume_all(&self) {
        self.transition(None, TaskAction::Resume);
    }

    pub fn manage_tasks(&self, ids: &[u64], action: TaskAction) {
        if action == TaskAction::Remove {
            self.remove_many(ids, false);
        } else {
            self.transition(Some(ids), action);
        }
    }

    /// Mark queued members paused before releasing the lock. A finishing worker can
    /// otherwise schedule another member halfway through a group pause.
    fn transition(&self, ids: Option<&[u64]>, action: TaskAction) {
        let selection = ids.map(|ids| ids.iter().copied().collect::<HashSet<_>>());
        let mut st = self.inner.state.lock().unwrap();
        let mut changed = Vec::new();
        let mut interrupted = false;
        for (id, e) in &mut st.tasks {
            if selection.as_ref().is_some_and(|set| !set.contains(id)) {
                continue;
            }
            match (action, e.rec.status) {
                (TaskAction::Pause, TaskStatus::Downloading) => {
                    e.restart = false;
                    if let Some(c) = &e.cancel {
                        c.cancel();
                    }
                    // Only report Paused once the worker has flushed and checkpointed.
                    interrupted = true;
                    continue;
                }
                (TaskAction::Pause, TaskStatus::Queued) => {
                    e.rec.status = TaskStatus::Paused;
                    interrupted = true;
                }
                (TaskAction::Resume, TaskStatus::Downloading) => {
                    // A quick resume may beat the last checkpoint of a pending pause.
                    if e.cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
                        e.restart = true;
                    }
                    continue;
                }
                (TaskAction::Resume, TaskStatus::Paused | TaskStatus::Failed)
                | (TaskAction::Retry, TaskStatus::Failed) => {
                    e.rec.status = TaskStatus::Queued;
                    e.rec.error = None;
                    e.rec.error_code = None;
                }
                _ => continue,
            }
            changed.push(view(e));
        }
        if interrupted {
            st.completed_cleanly = false;
        }
        if changed.is_empty() {
            return;
        }
        st.dirty = true;
        self.emit_changes(changed, vec![]);
        drop(st);
        self.persist();
        if action != TaskAction::Pause {
            self.pump();
        }
    }

    /// Replace an expired link while keeping downloaded data (validated on restart).
    pub fn refresh_url(&self, id: u64, url: &str) -> crate::Result<()> {
        let url = parse_url(url)?;
        let mut st = self.inner.state.lock().unwrap();
        let e = st.tasks.get_mut(&id).ok_or_else(|| EngineError::InvalidRequest("Download not found.".into()))?;
        if !matches!(e.rec.status, TaskStatus::Paused | TaskStatus::Failed) {
            return Err(EngineError::InvalidRequest("Pause the download before replacing its address.".into()));
        }
        // A replacement may point at a different server. Don't forward browser cookies,
        // bearer tokens, referrers or other request-specific headers to that server.
        if !parse_url(&e.rec.url).is_ok_and(|old| crate::probe::same_origin(&old, &url)) {
            e.rec.headers.clear();
        }
        e.rec.url = url.to_string();
        e.rec.status = TaskStatus::Queued;
        e.rec.error = None;
        e.rec.error_code = None;
        let _ = self.inner.events.send(Event::Changed { task: view(e) });
        st.dirty = true;
        drop(st);
        self.persist();
        self.pump();
        Ok(())
    }

    pub fn set_task_limits(&self, id: u64, speed_limit_kbps: Option<u64>, connections: Option<usize>) {
        let mut st = self.inner.state.lock().unwrap();
        if let Some(e) = st.tasks.get_mut(&id) {
            e.rec.speed_limit_kbps = speed_limit_kbps.filter(|v| *v > 0);
            e.limiter.set_rate(e.rec.speed_limit_kbps.unwrap_or(0).saturating_mul(1024));
            e.rec.connections = connections.map(|c| c.clamp(1, 32));
            st.dirty = true;
            self.persist();
        }
    }

    /// Remove from the list. Unfinished part files are always cleaned up; a finished file
    /// is deleted only when `delete_file` is explicitly requested.
    pub fn remove(&self, id: u64, delete_file: bool) {
        self.remove_many(&[id], delete_file);
    }

    fn remove_many(&self, ids: &[u64], delete_file: bool) {
        let mut st = self.inner.state.lock().unwrap();
        let entries: Vec<_> = ids.iter().filter_map(|id| st.tasks.remove(id)).collect();
        if entries.is_empty() {
            return;
        }
        let mut removed = Vec::with_capacity(entries.len());
        for e in &entries {
            removed.push(e.rec.id);
            if let Some(c) = &e.cancel {
                c.cancel();
            }
            if matches!(e.rec.status, TaskStatus::Downloading | TaskStatus::Queued) {
                st.completed_cleanly = false;
            }
        }
        st.dirty = true;
        self.emit_changes(vec![], removed);
        drop(st);
        for e in entries {
            if e.rec.status == TaskStatus::Completed && !delete_file {
                continue;
            }
            tokio::spawn(async move {
                // A slow connection can still be writing a checkpoint. Wait for this
                // particular job instead of guessing when its file handles are released.
                if e.cancel.is_some() {
                    e.stopped.cancelled().await;
                }
                if e.rec.status == TaskStatus::Completed {
                    if let Some(p) = e.rec.path {
                        let _ = tokio::fs::remove_file(p).await;
                    }
                } else if e.rec.media.is_some() {
                    let temp = e.rec.dir.join(format!(".devidm-media-{}", e.rec.id));
                    let _ = tokio::fs::remove_dir_all(temp).await;
                } else {
                    let path = e.shared.final_path.lock().unwrap().clone().or(e.rec.path);
                    if let Some(p) = path {
                        let _ = tokio::task::spawn_blocking(move || job::discard_partial(&p)).await;
                    }
                }
            });
        }
        self.persist();
        self.pump();
    }

    pub fn clear_completed(&self) {
        let ids: Vec<_> = self
            .inner
            .state
            .lock()
            .unwrap()
            .tasks
            .values()
            .filter(|e| e.rec.status == TaskStatus::Completed)
            .map(|e| e.rec.id)
            .collect();
        self.remove_many(&ids, false);
    }

    pub fn has_active(&self) -> bool {
        let st = self.inner.state.lock().unwrap();
        st.tasks.values().any(|e| matches!(e.rec.status, TaskStatus::Downloading | TaskStatus::Queued))
    }

    /// Stop everything and write state; call before exit.
    pub async fn shutdown(&self) {
        {
            let mut st = self.inner.state.lock().unwrap();
            st.shutting_down = true;
            for e in st.tasks.values_mut() {
                if let Some(cancel) = &e.cancel {
                    // A user pause may still be flushing. Only resume a running job on startup.
                    if !cancel.is_cancelled() {
                        e.restart = true;
                    }
                    cancel.cancel();
                }
            }
        }
        // Wait (bounded) for jobs to flush and checkpoint.
        for _ in 0..50 {
            let running = self.inner.state.lock().unwrap().tasks.values().any(|e| e.cancel.is_some());
            if !running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let manager = self.clone();
        let _ = tokio::task::spawn_blocking(move || manager.save_history(true)).await;
    }

    fn pump(&self) {
        let settings = self.settings();
        let mut to_start = Vec::new();
        let mut media_start = Vec::new();
        {
            let mut st = self.inner.state.lock().unwrap();
            if st.shutting_down {
                return;
            }
            let running = st.tasks.values().filter(|e| e.cancel.is_some()).count();
            let free = settings.max_concurrent.saturating_sub(running);
            for e in
                st.tasks.values_mut().filter(|e| e.rec.status == TaskStatus::Queued && e.cancel.is_none()).take(free)
            {
                let token = CancellationToken::new();
                e.cancel = Some(token.clone());
                e.stopped = CancellationToken::new();
                e.restart = false;
                let stopped = e.stopped.clone().drop_guard();
                e.rec.status = TaskStatus::Downloading;
                e.rec.error = None;
                e.last_sample = Some((Instant::now(), e.rec.downloaded));
                e.speed = 0.0;
                e.shared = JobShared::new();
                e.shared.downloaded.store(e.rec.downloaded, Ordering::Relaxed);
                if let Some(t) = e.rec.total {
                    e.shared.total.store(t, Ordering::Relaxed);
                }
                if let Some(spec) = e.rec.media.clone() {
                    let limit = [settings.speed_limit_kbps, e.rec.speed_limit_kbps.unwrap_or(0)]
                        .into_iter()
                        .filter(|v| *v > 0)
                        .min()
                        .unwrap_or(0);
                    let temp = e.rec.dir.join(format!(".devidm-media-{}", e.rec.id));
                    media_start.push((
                        e.rec.id,
                        spec,
                        e.rec.url.clone(),
                        e.rec.dir.clone(),
                        temp,
                        limit,
                        e.rec.headers.clone(),
                        settings.sign_in_for(e.rec.source.as_deref()),
                        settings.proxy.clone(),
                        e.shared.clone(),
                        token,
                        stopped,
                    ));
                    let _ = self.inner.events.send(Event::Changed { task: view(e) });
                    continue;
                }
                let cfg = JobConfig {
                    url: e.rec.url.clone(),
                    dir: e.rec.dir.clone(),
                    file_name: e.rec.file_name.clone(),
                    connections: e.rec.connections.unwrap_or(settings.connections_per_download),
                    headers: e.rec.headers.clone(),
                    expected_sha256: e.rec.expected_sha256.clone(),
                    compute_sha256: settings.compute_sha256,
                    max_retries: settings.max_retries,
                    min_segment: job::DEFAULT_MIN_SEGMENT,
                    stall_timeout: Duration::from_secs(settings.stall_timeout_secs),
                };
                to_start.push((e.rec.id, cfg, e.shared.clone(), e.rec.path.clone(), token, e.limiter.clone(), stopped));
                let _ = self.inner.events.send(Event::Changed { task: view(e) });
            }
            share_connections(&st, settings.connections_per_download);
            if !to_start.is_empty() || !media_start.is_empty() {
                st.dirty = true;
                if !st.was_busy {
                    st.completed_cleanly = true;
                }
                st.was_busy = true;
            }
        }
        for (id, spec, url, dir, temp, limit, headers, sign_in, proxy, shared, token, stopped) in media_start {
            let m = self.clone();
            let tools = Tools::locate(&self.inner.data_dir);
            tokio::spawn(async move {
                let _stopped = stopped;
                let res = media::run(
                    &tools,
                    &url,
                    &spec,
                    &dir,
                    &temp,
                    limit,
                    &headers,
                    &sign_in,
                    proxy.as_deref(),
                    shared.clone(),
                    token,
                )
                .await;
                m.finish(id, &shared, res);
            });
        }
        for (id, cfg, shared, resume, token, limiter, stopped) in to_start {
            let m = self.clone();
            let client = self.inner.client.read().unwrap().clone();
            let global = self.inner.global.clone();
            tokio::spawn(async move {
                let _stopped = stopped;
                let res = job::run(&client, &cfg, shared.clone(), resume, token, vec![global, limiter]).await;
                m.finish(id, &shared, res);
            });
        }
    }

    fn finish(&self, id: u64, shared: &JobShared, res: crate::Result<job::JobOutcome>) {
        {
            let mut st = self.inner.state.lock().unwrap();
            let Some(e) = st.tasks.get_mut(&id) else { return };
            e.cancel = None;
            e.speed = 0.0;
            e.rec.path = shared.final_path.lock().unwrap().clone().or(e.rec.path.take());
            e.rec.total = shared.total();
            e.rec.downloaded = shared.downloaded.load(Ordering::Relaxed);
            e.rec.resumable = shared.info.lock().unwrap().as_ref().map(|i| i.accepts_ranges);
            let ev = match res {
                Ok(out) => {
                    e.rec.status = TaskStatus::Completed;
                    e.rec.headers.clear();
                    e.rec.path = Some(out.path);
                    e.rec.downloaded = out.size;
                    e.rec.total = Some(out.size);
                    e.rec.sha256 = out.sha256;
                    e.rec.checksum_verified = out.checksum_verified;
                    e.rec.completed_at = Some(now());
                    e.rec.file_name =
                        e.rec.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string());
                    if let Some(n) = &e.rec.file_name {
                        // Media keeps its Video/Music category (a playlist's "name" is a folder).
                        let guessed = category_for(n);
                        if e.rec.media.is_none() || guessed != "Other" {
                            e.rec.category = guessed.to_string();
                        }
                    }
                    Event::Completed { task: view(e) }
                }
                Err(EngineError::Cancelled) => {
                    e.rec.status = if e.restart { TaskStatus::Queued } else { TaskStatus::Paused };
                    Event::Changed { task: view(e) }
                }
                Err(err) => {
                    e.rec.status = TaskStatus::Failed;
                    e.rec.error = Some(err.to_string());
                    e.rec.error_code = Some(err.code().to_string());
                    Event::Failed { task: view(e) }
                }
            };
            if matches!(ev, Event::Failed { .. }) {
                st.completed_cleanly = false;
            }
            st.dirty = true;
            let _ = self.inner.events.send(ev);
        }
        self.persist();
        self.pump();
    }

    fn spawn_ticker(&self) {
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(500));
            let mut last_persist = Instant::now();
            loop {
                interval.tick().await;
                let Some(inner) = weak.upgrade() else { return };
                let m = Manager { inner };
                {
                    let mut st = m.inner.state.lock().unwrap();
                    let now = Instant::now();
                    let mut out = Vec::new();
                    let mut total = 0f64;
                    for e in st.tasks.values_mut().filter(|e| e.cancel.is_some()) {
                        let d = e.shared.downloaded.load(Ordering::Relaxed);
                        if let Some((t, prev)) = e.last_sample {
                            let dt = now.duration_since(t).as_secs_f64().max(0.001);
                            let inst = d.saturating_sub(prev) as f64 / dt;
                            e.speed = if e.speed == 0.0 { inst } else { e.speed * 0.7 + inst * 0.3 };
                        }
                        e.last_sample = Some((now, d));
                        e.rec.downloaded = d;
                        e.rec.total = e.shared.total();
                        // Persist the chosen path immediately so a crash resumes into the
                        // same part file instead of starting a new "(1)" copy.
                        if e.rec.path.is_none() {
                            e.rec.path = e.shared.final_path.lock().unwrap().clone();
                        }
                        total += e.speed;
                        out.push(view(e));
                    }
                    let busy =
                        st.tasks.values().any(|e| matches!(e.rec.status, TaskStatus::Downloading | TaskStatus::Queued));
                    let idle_now = st.was_busy && !busy;
                    if idle_now {
                        st.was_busy = false;
                    }
                    if !out.is_empty() {
                        st.dirty = true;
                        let _ = m.inner.events.send(Event::Tick { tasks: out, total_speed: total as u64 });
                    }
                    if idle_now && !st.shutting_down {
                        let _ = m.inner.events.send(Event::QueueIdle { completed: st.completed_cleanly });
                    }
                }
                if last_persist.elapsed() > Duration::from_secs(3) {
                    m.persist();
                    last_persist = Instant::now();
                }
            }
        });
    }

    // At most one background write and one pending wakeup per manager. Snapshot
    // *after* taking the writer lock so a stale save cannot replace a newer snapshot.
    fn persist(&self) {
        let _ = self.inner.persist_requested.try_send(());
    }

    fn spawn_writer(&self, mut requests: tokio::sync::mpsc::Receiver<()>) {
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            while requests.recv().await.is_some() {
                let Some(inner) = weak.upgrade() else { return };
                let _ = tokio::task::spawn_blocking(move || Manager { inner }.save_history(false)).await;
            }
        });
    }

    fn save_history(&self, force: bool) {
        let _writer = self.inner.writer.lock().unwrap();
        let store = {
            let mut st = self.inner.state.lock().unwrap();
            if !force && !st.dirty {
                return;
            }
            st.dirty = false;
            Store {
                next_id: st.next_id,
                next_group_id: st.next_group_id,
                tasks: st.tasks.values().map(|e| e.rec.clone()).collect(),
            }
        };
        let bytes = serde_json::to_vec(&store).expect("serialize store");
        if let Err(e) = atomic_write(&self.inner.data_dir.join("tasks.json"), &bytes) {
            // The ticker will retry instead of losing the last set of changes.
            self.inner.state.lock().unwrap().dirty = true;
            tracing::warn!(error = %e, "could not save download history");
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    /// Where yt-dlp / FFmpeg were found right now (checked fresh, so an install is seen at once).
    pub fn media_tools(&self) -> Tools {
        Tools::locate(&self.inner.data_dir)
    }

    /// Ask yt-dlp what a link offers, without downloading it. `source` is who asked ("manual",
    /// "cli", [`ASSISTANT_SOURCE`]…); it decides whether the video sign-in may be used.
    pub async fn media_inspect(
        &self,
        url: &str,
        playlist: bool,
        source: Option<&str>,
    ) -> crate::Result<media::MediaInfo> {
        let url = parse_url(url)?;
        let settings = self.settings();
        let sign_in = settings.sign_in_for(source);
        media::inspect(&self.media_tools(), url.as_str(), playlist, &sign_in, settings.proxy.as_deref()).await
    }

    /// List a Hugging Face repository and the choices it offers (nothing is downloaded).
    pub async fn hf_inspect(&self, repo: &str, token: Option<&str>) -> crate::Result<hf::Inspection> {
        let repo = hf::parse_repo(repo)?;
        let client = self.inner.client.read().unwrap().clone();
        hf::inspect(&client, &hf::endpoint(), &repo, token).await
    }

    /// Queue the chosen files of a Hugging Face repository as ordinary downloads, saved under
    /// `<dir or Downloads\Models>\owner__name\…`. Files already present with the right size, and
    /// files already queued, are skipped and reported rather than downloaded twice.
    pub async fn hf_add(
        &self,
        repo: &str,
        paths: &[String],
        token: Option<&str>,
        dir: Option<PathBuf>,
    ) -> crate::Result<hf::Added> {
        self.hf_add_with_options(repo, paths, token, dir, false).await
    }

    pub async fn hf_add_with_options(
        &self,
        repo: &str,
        paths: &[String],
        token: Option<&str>,
        dir: Option<PathBuf>,
        start_paused: bool,
    ) -> crate::Result<hf::Added> {
        let repo = hf::parse_repo(repo)?;
        let ins = self.hf_inspect(&repo.id_with_revision(), token).await?;
        let endpoint = hf::endpoint();
        let base = dir.unwrap_or_else(|| self.settings().download_dir.join("Models")).join(repo.folder_name());
        let headers = hf::auth_headers(token);
        let mut added = hf::Added::default();
        let files: HashMap<_, _> = ins.files.iter().map(|f| (f.path.as_str(), f)).collect();
        let mut requests = Vec::new();
        let mut selected = Vec::new();
        for p in paths {
            let Some(&f) = files.get(p.as_str()) else {
                return Err(EngineError::Hf(format!("'{p}' is not a file in this repository.")));
            };
            let mut target = base.clone();
            let mut parts: Vec<&str> = f.path.split('/').collect();
            let name = parts.pop().unwrap_or_default().to_string();
            for d in parts {
                target.push(d);
            }
            if std::fs::metadata(target.join(&name)).is_ok_and(|m| m.is_file() && m.len() == f.size) {
                added.skipped.push(format!("{} (already downloaded)", f.path));
                continue;
            }
            let url = hf::file_url(&endpoint, &repo, &f.path);
            selected.push(f);
            requests.push(AddRequest {
                url,
                start_paused,
                dir: Some(target),
                file_name: Some(name),
                headers: headers.clone(),
                expected_sha256: f.sha256.clone(),
                source: Some("huggingface".into()),
                ..Default::default()
            });
        }
        if !requests.is_empty() {
            let group = (requests.len() > 1).then(|| GroupTarget::New { name: repo.id.chars().take(80).collect() });
            let batch = self.add_batch(requests, group)?;
            added.ids = batch.ids;
            let mut skipped = batch.skipped_indices.into_iter().peekable();
            for (index, f) in selected.into_iter().enumerate() {
                if skipped.next_if_eq(&index).is_some() {
                    added.skipped.push(format!("{} (already in the queue)", f.path));
                } else {
                    added.bytes = added.bytes.saturating_add(f.size);
                }
            }
        }
        Ok(added)
    }
}

fn view(e: &Entry) -> TaskView {
    let r = &e.rec;
    let active = e.cancel.is_some();
    let downloaded = if active { e.shared.downloaded.load(Ordering::Relaxed) } else { r.downloaded };
    let total = if active { e.shared.total().or(r.total) } else { r.total };
    let speed = e.speed.max(0.0) as u64;
    let eta_secs = match (total, speed) {
        (Some(t), s) if s > 0 && t >= downloaded => Some((t - downloaded) / s),
        _ => None,
    };
    let name = r
        .path
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .or_else(|| r.file_name.clone())
        .or_else(|| url::Url::parse(&r.url).ok().and_then(|u| crate::probe::filename_from_url(&u)))
        .unwrap_or_else(|| "download".into());
    TaskView {
        id: r.id,
        group: r.group.clone(),
        url: r.url.clone(),
        host: url::Url::parse(&r.url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default(),
        executable: crate::fsutil::is_executable_name(&name),
        media: r.media.is_some(),
        name,
        path: r.path.clone(),
        dir: r.dir.clone(),
        status: r.status,
        phase: if active { e.shared.phase() } else { Phase::Idle },
        total,
        downloaded,
        speed,
        eta_secs,
        connections: if active { e.shared.active_connections.load(Ordering::Relaxed) } else { 0 },
        retries: e.shared.retries.load(Ordering::Relaxed),
        error: r.error.clone(),
        error_code: r.error_code.clone(),
        category: r.category.clone(),
        created_at: r.created_at,
        completed_at: r.completed_at,
        sha256: r.sha256.clone(),
        checksum_verified: r.checksum_verified,
        resumable: r.resumable.or_else(|| e.shared.info.lock().unwrap().as_ref().map(|i| i.accepts_ranges)),
    }
}

/// Canonical form used to compare addresses: parsed, lower-cased host, no fragment.
fn normalize_url(raw: &str) -> Option<String> {
    let mut u = parse_url(raw.trim()).ok()?;
    u.set_fragment(None);
    Some(u.to_string())
}

#[cfg(test)]
mod tests {
    use super::normalize_url;

    #[test]
    fn host_growth_budget_gives_back_unneeded_slots_and_honors_smaller_limits() {
        use super::{assign_worker_shares, JobShared};
        let jobs: Vec<_> = (0..6).map(|_| JobShared::new()).collect();
        let mut all: Vec<_> = jobs.iter().map(|j| (32, j.as_ref())).collect();
        assign_worker_shares(&mut all);
        let initial: Vec<_> = jobs.iter().map(|j| j.worker_target(32)).collect();
        assert!(initial.iter().all(|n| (5..=6).contains(n)));
        assert_eq!(initial.iter().sum::<usize>(), 32);

        // Two jobs are capped by the user. The rest of the slots go to
        // the uncapped job and can be redistributed when a file completes.
        assign_worker_shares(&mut [(32, &jobs[0]), (1, &jobs[1]), (3, &jobs[2])]);
        assert_eq!(jobs[0].worker_target(32), 28);
        assert_eq!(jobs[1].worker_target(32), 1);
        assert_eq!(jobs[2].worker_target(32), 3);
        assign_worker_shares(&mut [(32, &jobs[0])]);
        assert_eq!(jobs[0].worker_target(32), 32);
        assert_eq!(jobs[0].worker_target(2), 2);
    }

    #[test]
    fn normalizes_for_duplicate_matching() {
        assert_eq!(normalize_url("https://Example.com/a.zip#top"), normalize_url("https://example.com/a.zip"));
        assert_ne!(normalize_url("https://example.com/a.zip?x=1"), normalize_url("https://example.com/a.zip?x=2"));
        assert_eq!(normalize_url("not a url"), None);
        assert_eq!(normalize_url("ftp://example.com/a.zip"), None);
    }

    #[test]
    fn assistant_requests_never_use_the_video_sign_in() {
        use super::{Settings, SignIn, ASSISTANT_SOURCE};
        let firefox = SignIn::Browser { browser: "firefox".into() };
        let s = Settings { media_sign_in: firefox.clone(), ..Default::default() };
        assert_eq!(s.sign_in_for(Some(ASSISTANT_SOURCE)), SignIn::Off);
        for source in [None, Some("manual"), Some("clipboard"), Some("cli"), Some("chrome")] {
            assert_eq!(s.sign_in_for(source), firefox, "{source:?}");
        }
        assert_eq!(Settings::default().sign_in_for(Some("manual")), SignIn::Off, "off unless turned on");
        // Settings files written before this option existed still load, with sign-in off.
        let old: Settings = serde_json::from_str(r#"{"max_concurrent": 2}"#).unwrap();
        assert_eq!(old.media_sign_in, SignIn::Off);
    }

    #[tokio::test]
    async fn a_proxy_the_video_tools_cannot_use_is_not_saved() {
        let dir = std::env::temp_dir().join(format!("devidm-proxy-setting-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let m = super::Manager::open(&dir).unwrap();
        let mut s = m.settings();
        for bad in ["ftp://host:21", "http://host:8080 --exec calc", "http://host:8080/path"] {
            s.proxy = Some(bad.into());
            let e = m.set_settings(s.clone()).expect_err(bad).to_string();
            assert!(e.contains("Settings › Network"), "{bad}: {e}");
            assert_eq!(m.settings().proxy, None, "nothing saved");
        }
        s.proxy = Some("socks5://127.0.0.1".into());
        m.set_settings(s).unwrap();
        assert_eq!(m.settings().proxy.as_deref(), Some("socks5://127.0.0.1"));
        m.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
