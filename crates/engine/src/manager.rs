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
use std::collections::BTreeMap;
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
            max_concurrent: 3,
            connections_per_download: 16,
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
    fn client_options(&self) -> ClientOptions {
        ClientOptions {
            user_agent: self.user_agent.clone(),
            proxy: self.proxy.clone(),
            ipv4_only: self.ipv4_only,
            ..Default::default()
        }
    }

    /// The video sign-in a request from `source` may use. The extension's shared sign-in is the
    /// file kept under `data_dir`.
    fn sign_in_for(&self, source: Option<&str>, data_dir: &Path) -> SignIn {
        match &self.media_sign_in {
            _ if source == Some(ASSISTANT_SOURCE) => SignIn::Off,
            SignIn::Extension { .. } => SignIn::Extension { file: media::shared_cookies_file(data_dir) },
            other => other.clone(),
        }
    }
}

/// What the app holds of the sign-in the Devidm extension shared (never the cookies themselves).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SharedSignIn {
    /// "chrome", "edge", "brave", "opera", "firefox" or "browser".
    pub browser: String,
    /// Seconds since 1970.
    pub updated_at: u64,
    pub cookies: usize,
}

fn shared_sign_in_meta(data_dir: &Path) -> PathBuf {
    data_dir.join("sign-in").join("extension.json")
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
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
    Tick { tasks: Vec<TaskView>, total_speed: u64 },
    Changed { task: TaskView },
    Removed { id: u64 },
    Completed { task: TaskView },
    Failed { task: TaskView },
    /// Nothing queued or downloading any more (used for after-completion actions).
    QueueIdle,
}

struct Entry {
    rec: TaskRecord,
    shared: Arc<JobShared>,
    cancel: Option<CancellationToken>,
    limiter: Arc<RateLimiter>,
    speed: f64,
    last_sample: Option<(Instant, u64)>,
}

struct State {
    tasks: BTreeMap<u64, Entry>,
    next_id: u64,
    dirty: bool,
    was_busy: bool,
}

struct Inner {
    data_dir: PathBuf,
    state: Mutex<State>,
    settings: RwLock<Settings>,
    client: RwLock<reqwest::Client>,
    global: Arc<RateLimiter>,
    events: broadcast::Sender<Event>,
}

#[derive(Clone)]
pub struct Manager {
    inner: Arc<Inner>,
}

#[derive(Serialize, Deserialize)]
struct Store {
    next_id: u64,
    tasks: Vec<TaskRecord>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl Manager {
    /// Load settings and history from `data_dir` and start the scheduler.
    /// Must be called inside a Tokio runtime.
    pub fn open(data_dir: impl Into<PathBuf>) -> crate::Result<Self> {
        let data_dir = data_dir.into();
        std::fs::create_dir_all(&data_dir)?;
        let settings: Settings = std::fs::read(data_dir.join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let store: Store = std::fs::read(data_dir.join("tasks.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Store { next_id: 1, tasks: Vec::new() });

        let mut tasks = BTreeMap::new();
        for mut rec in store.tasks {
            if matches!(rec.status, TaskStatus::Downloading | TaskStatus::Queued) {
                // Interrupted by a crash, shutdown or reboot.
                rec.status = if settings.auto_resume { TaskStatus::Queued } else { TaskStatus::Paused };
            }
            let shared = JobShared::new();
            shared.downloaded.store(rec.downloaded, Ordering::Relaxed);
            if let Some(t) = rec.total {
                shared.total.store(t, Ordering::Relaxed);
            }
            let limiter = Arc::new(RateLimiter::new(rec.speed_limit_kbps.unwrap_or(0) * 1024));
            tasks.insert(rec.id, Entry { rec, shared, cancel: None, limiter, speed: 0.0, last_sample: None });
        }
        let next_id = store.next_id.max(tasks.keys().last().map(|k| k + 1).unwrap_or(1));

        let client = build_client(&settings.client_options())?;
        let (events, _) = broadcast::channel(256);
        let global = Arc::new(RateLimiter::new(settings.speed_limit_kbps * 1024));
        let m = Manager {
            inner: Arc::new(Inner {
                data_dir,
                state: Mutex::new(State { tasks, next_id, dirty: false, was_busy: false }),
                settings: RwLock::new(settings),
                client: RwLock::new(client),
                global,
                events,
            }),
        };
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
        s.max_concurrent = s.max_concurrent.clamp(1, 32);
        s.connections_per_download = s.connections_per_download.clamp(1, 32);
        s.stall_timeout_secs = s.stall_timeout_secs.clamp(5, 600);
        s.media_sign_in = match s.media_sign_in {
            SignIn::Extension { .. } => SignIn::Extension { file: PathBuf::new() }, // never a path from outside
            other => other,
        };
        s.media_sign_in.validate().map_err(EngineError::Media)?;
        // The same check yt-dlp's downloads make, so a proxy they could not use is refused here.
        media::Proxy::from_setting(s.proxy.as_deref()).map_err(EngineError::Media)?;
        let client = build_client(&s.client_options())?;
        *self.inner.client.write().unwrap() = client;
        self.inner.global.set_rate(s.speed_limit_kbps * 1024);
        let bytes = serde_json::to_vec_pretty(&s).expect("serialize settings");
        atomic_write(&self.inner.data_dir.join("settings.json"), &bytes)?;
        let uses_shared = matches!(s.media_sign_in, SignIn::Extension { .. });
        *self.inner.settings.write().unwrap() = s;
        if !uses_shared {
            // Chosen something else: the app no longer keeps what the extension shared.
            self.forget_shared_sign_in();
        }
        self.pump();
        Ok(())
    }

    /// Keep the sign-in the Devidm extension shares (`browser` is where it came from). Accepted only
    /// while Settings › Video sign-in is set to use it; refusals are written for the extension's
    /// popup. Cookies that show no signed-in account replace nothing and delete the copy kept, so
    /// signing out in the browser signs Devidm out too.
    pub fn store_shared_sign_in(&self, browser: &str, cookies: &[media::SharedCookie]) -> std::result::Result<SharedSignIn, String> {
        if !matches!(self.settings().media_sign_in, SignIn::Extension { .. }) {
            return Err("Devidm isn't set to use it yet. In Devidm, open Settings › Video sign-in and choose “Chrome, Edge, Brave or Opera”.".into());
        }
        let text = media::netscape_cookies(cookies)?;
        if !media::signed_in(cookies) {
            self.forget_shared_sign_in();
            return Err("This browser isn't signed in to YouTube. Sign in at youtube.com, then open the Devidm extension again.".into());
        }
        let browser = if !browser.is_empty() && browser.len() <= 20 && browser.chars().all(|c| c.is_ascii_lowercase()) { browser } else { "browser" };
        let info = SharedSignIn {
            browser: browser.to_string(),
            updated_at: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            cookies: text.lines().filter(|l| !l.is_empty() && (!l.starts_with('#') || l.starts_with("#HttpOnly_"))).count(),
        };
        let file = media::shared_cookies_file(&self.inner.data_dir);
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(file.parent().expect("sign-in folder"))?;
            atomic_write(&file, text.as_bytes())?;
            atomic_write(&shared_sign_in_meta(&self.inner.data_dir), &serde_json::to_vec_pretty(&info).expect("serialize"))
        };
        write().map_err(|e| format!("Devidm couldn't save the sign-in: {e}"))?;
        Ok(info)
    }

    /// Delete the sign-in the extension shared, if the app has one.
    pub fn forget_shared_sign_in(&self) {
        let _ = std::fs::remove_file(media::shared_cookies_file(&self.inner.data_dir));
        let _ = std::fs::remove_file(shared_sign_in_meta(&self.inner.data_dir));
    }

    /// Where the sign-in shared by the extension came from and when, if the app has one.
    pub fn shared_sign_in(&self) -> Option<SharedSignIn> {
        if !media::shared_cookies_file(&self.inner.data_dir).is_file() {
            return None;
        }
        std::fs::read(shared_sign_in_meta(&self.inner.data_dir)).ok().and_then(|b| serde_json::from_slice(&b).ok())
    }

    pub fn add(&self, req: AddRequest) -> crate::Result<u64> {
        let url = parse_url(&req.url)?;
        if let Some(m) = &req.media {
            m.validate().map_err(EngineError::Media)?;
        }
        let settings = self.settings();
        let guess = req
            .file_name
            .clone()
            .or_else(|| crate::probe::filename_from_url(&url))
            .unwrap_or_default();
        let category = match &req.media {
            Some(m) if m.audio_only.is_some() => "Music".to_string(),
            Some(_) => "Video".to_string(),
            None => category_for(&guess).to_string(),
        };
        let dir = req.dir.clone().unwrap_or_else(|| {
            if settings.organize_by_category {
                settings.download_dir.join(&category)
            } else {
                settings.download_dir.clone()
            }
        });
        let id = {
            let mut st = self.inner.state.lock().unwrap();
            let id = st.next_id;
            st.next_id += 1;
            let rec = TaskRecord {
                id,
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
                expected_sha256: req.expected_sha256.filter(|s| !s.trim().is_empty()),
                sha256: None,
                checksum_verified: false,
                connections: req.connections,
                speed_limit_kbps: None,
                resumable: None,
                source: req.source,
                media: req.media,
            };
            st.tasks.insert(
                id,
                Entry {
                    rec,
                    shared: JobShared::new(),
                    cancel: None,
                    limiter: Arc::new(RateLimiter::unlimited()),
                    speed: 0.0,
                    last_sample: None,
                },
            );
            st.dirty = true;
            let v = view(st.tasks.get(&id).unwrap());
            let _ = self.inner.events.send(Event::Changed { task: v });
            id
        };
        self.persist();
        self.pump();
        Ok(id)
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
        let mut st = self.inner.state.lock().unwrap();
        if let Some(e) = st.tasks.get_mut(&id) {
            match e.rec.status {
                TaskStatus::Downloading => {
                    if let Some(c) = &e.cancel {
                        c.cancel(); // job task sets Paused once data is flushed
                    }
                }
                TaskStatus::Queued => {
                    e.rec.status = TaskStatus::Paused;
                    let _ = self.inner.events.send(Event::Changed { task: view(e) });
                    st.dirty = true;
                }
                _ => {}
            }
        }
    }

    pub fn resume(&self, id: u64) {
        {
            let mut st = self.inner.state.lock().unwrap();
            if let Some(e) = st.tasks.get_mut(&id) {
                if matches!(e.rec.status, TaskStatus::Paused | TaskStatus::Failed) {
                    e.rec.status = TaskStatus::Queued;
                    e.rec.error = None;
                    e.rec.error_code = None;
                    let _ = self.inner.events.send(Event::Changed { task: view(e) });
                    st.dirty = true;
                }
            }
        }
        self.pump();
    }

    pub fn pause_all(&self) {
        let ids: Vec<u64> = self.inner.state.lock().unwrap().tasks.keys().copied().collect();
        ids.into_iter().for_each(|id| self.pause(id));
    }

    pub fn resume_all(&self) {
        let ids: Vec<u64> = self.inner.state.lock().unwrap().tasks.keys().copied().collect();
        ids.into_iter().for_each(|id| self.resume(id));
    }

    /// Replace an expired link while keeping downloaded data (validated on restart).
    pub fn refresh_url(&self, id: u64, url: &str) -> crate::Result<()> {
        let url = parse_url(url)?;
        let mut st = self.inner.state.lock().unwrap();
        if let Some(e) = st.tasks.get_mut(&id) {
            if e.rec.status != TaskStatus::Downloading {
                e.rec.url = url.to_string();
                st.dirty = true;
            }
        }
        drop(st);
        self.resume(id);
        Ok(())
    }

    pub fn set_task_limits(&self, id: u64, speed_limit_kbps: Option<u64>, connections: Option<usize>) {
        let mut st = self.inner.state.lock().unwrap();
        if let Some(e) = st.tasks.get_mut(&id) {
            e.rec.speed_limit_kbps = speed_limit_kbps.filter(|v| *v > 0);
            e.limiter.set_rate(e.rec.speed_limit_kbps.unwrap_or(0) * 1024);
            e.rec.connections = connections.map(|c| c.clamp(1, 32));
            st.dirty = true;
        }
    }

    /// Remove from the list. Unfinished part files are always cleaned up; a finished file
    /// is deleted only when `delete_file` is explicitly requested.
    pub fn remove(&self, id: u64, delete_file: bool) {
        let entry = self.inner.state.lock().unwrap().tasks.remove(&id);
        if let Some(e) = entry {
            if let Some(c) = &e.cancel {
                c.cancel();
            }
            if e.rec.media.is_some() && e.rec.status != TaskStatus::Completed {
                // Partial media files live in a per-task folder; removing the task removes them.
                let temp = e.rec.dir.join(format!(".devidm-media-{}", e.rec.id));
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    let _ = tokio::fs::remove_dir_all(&temp).await;
                });
            }
            if let Some(p) = e.rec.path.clone() {
                let completed = e.rec.status == TaskStatus::Completed;
                tokio::spawn(async move {
                    // Give a running job a moment to release its file handle.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    if completed {
                        if delete_file {
                            let _ = tokio::fs::remove_file(&p).await;
                        }
                    } else {
                        job::discard_partial(&p);
                    }
                });
            }
            self.inner.state.lock().unwrap().dirty = true;
            let _ = self.inner.events.send(Event::Removed { id });
            self.persist();
            self.pump();
        }
    }

    pub fn clear_completed(&self) {
        let ids: Vec<u64> = {
            let st = self.inner.state.lock().unwrap();
            st.tasks.values().filter(|e| e.rec.status == TaskStatus::Completed).map(|e| e.rec.id).collect()
        };
        ids.into_iter().for_each(|id| self.remove(id, false));
    }

    pub fn has_active(&self) -> bool {
        let st = self.inner.state.lock().unwrap();
        st.tasks.values().any(|e| matches!(e.rec.status, TaskStatus::Downloading | TaskStatus::Queued))
    }

    /// Stop everything and write state; call before exit.
    pub async fn shutdown(&self) {
        let tokens: Vec<CancellationToken> = {
            let st = self.inner.state.lock().unwrap();
            st.tasks.values().filter_map(|e| e.cancel.clone()).collect()
        };
        for t in &tokens {
            t.cancel();
        }
        // Wait (bounded) for jobs to flush and checkpoint.
        for _ in 0..50 {
            let running = self.inner.state.lock().unwrap().tasks.values().any(|e| e.cancel.is_some());
            if !running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.persist_force();
    }

    fn pump(&self) {
        let settings = self.settings();
        let mut to_start = Vec::new();
        let mut media_start = Vec::new();
        {
            let mut st = self.inner.state.lock().unwrap();
            let running = st.tasks.values().filter(|e| e.cancel.is_some()).count();
            let free = settings.max_concurrent.saturating_sub(running);
            for e in st.tasks.values_mut().filter(|e| e.rec.status == TaskStatus::Queued && e.cancel.is_none()).take(free) {
                let token = CancellationToken::new();
                e.cancel = Some(token.clone());
                e.rec.status = TaskStatus::Downloading;
                e.rec.error = None;
                e.last_sample = None;
                e.speed = 0.0;
                e.shared = JobShared::new();
                e.shared.downloaded.store(e.rec.downloaded, Ordering::Relaxed);
                if let Some(t) = e.rec.total {
                    e.shared.total.store(t, Ordering::Relaxed);
                }
                if let Some(spec) = e.rec.media.clone() {
                    let limit = [settings.speed_limit_kbps, e.rec.speed_limit_kbps.unwrap_or(0)].into_iter().filter(|v| *v > 0).min().unwrap_or(0);
                    let temp = e.rec.dir.join(format!(".devidm-media-{}", e.rec.id));
                    let sign_in = settings.sign_in_for(e.rec.source.as_deref(), &self.inner.data_dir);
                    let proxy = settings.proxy.clone();
                    media_start.push((e.rec.id, spec, e.rec.url.clone(), e.rec.dir.clone(), temp, limit, e.rec.headers.clone(), sign_in, proxy, e.shared.clone(), token));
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
                    min_segment: 1024 * 1024,
                    stall_timeout: Duration::from_secs(settings.stall_timeout_secs),
                };
                to_start.push((e.rec.id, cfg, e.shared.clone(), e.rec.path.clone(), token, e.limiter.clone()));
                let _ = self.inner.events.send(Event::Changed { task: view(e) });
            }
            if !to_start.is_empty() || !media_start.is_empty() {
                st.dirty = true;
                st.was_busy = true;
            }
        }
        for (id, spec, url, dir, temp, limit, headers, sign_in, proxy, shared, token) in media_start {
            let m = self.clone();
            let tools = Tools::locate(&self.inner.data_dir);
            tokio::spawn(async move {
                let res = media::run(&tools, &url, &spec, &dir, &temp, limit, &headers, &sign_in, proxy.as_deref(), shared.clone(), token).await;
                m.finish(id, &shared, res);
            });
        }
        for (id, cfg, shared, resume, token, limiter) in to_start {
            let m = self.clone();
            let client = self.inner.client.read().unwrap().clone();
            let global = self.inner.global.clone();
            tokio::spawn(async move {
                let res = job::run(&client, &cfg, shared.clone(), resume, token, vec![global, limiter]).await;
                m.finish(id, &shared, res);
            });
        }
    }

    fn finish(&self, id: u64, shared: &JobShared, res: crate::Result<job::JobOutcome>) {
        let event = {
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
                    e.rec.path = Some(out.path);
                    e.rec.downloaded = out.size;
                    e.rec.total = Some(out.size);
                    e.rec.sha256 = out.sha256;
                    e.rec.checksum_verified = out.checksum_verified;
                    e.rec.completed_at = Some(now());
                    e.rec.file_name = e.rec.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string());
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
                    e.rec.status = TaskStatus::Paused;
                    Event::Changed { task: view(e) }
                }
                Err(err) => {
                    e.rec.status = TaskStatus::Failed;
                    e.rec.error = Some(err.to_string());
                    e.rec.error_code = Some(err.code().to_string());
                    Event::Failed { task: view(e) }
                }
            };
            st.dirty = true;
            ev
        };
        let _ = self.inner.events.send(event);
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
                let (tasks, total_speed, idle_now) = {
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
                    let busy = st.tasks.values().any(|e| matches!(e.rec.status, TaskStatus::Downloading | TaskStatus::Queued));
                    let idle_now = st.was_busy && !busy;
                    if idle_now {
                        st.was_busy = false;
                    }
                    if !out.is_empty() {
                        st.dirty = true;
                    }
                    (out, total as u64, idle_now)
                };
                if !tasks.is_empty() {
                    let _ = m.inner.events.send(Event::Tick { tasks, total_speed });
                }
                if idle_now {
                    let _ = m.inner.events.send(Event::QueueIdle);
                }
                if last_persist.elapsed() > Duration::from_secs(3) {
                    m.persist();
                    last_persist = Instant::now();
                }
            }
        });
    }

    fn persist(&self) {
        let bytes = {
            let mut st = self.inner.state.lock().unwrap();
            if !st.dirty {
                return;
            }
            st.dirty = false;
            store_bytes(&st)
        };
        let path = self.inner.data_dir.join("tasks.json");
        // Off the async threads; atomic so a crash never leaves a truncated history.
        std::thread::spawn(move || {
            static LOCK: Mutex<()> = Mutex::new(());
            let _g = LOCK.lock().unwrap();
            let _ = atomic_write(&path, &bytes);
        });
    }

    fn persist_force(&self) {
        let bytes = store_bytes(&self.inner.state.lock().unwrap());
        let _ = atomic_write(&self.inner.data_dir.join("tasks.json"), &bytes);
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
    pub async fn media_inspect(&self, url: &str, playlist: bool, source: Option<&str>) -> crate::Result<media::MediaInfo> {
        let url = parse_url(url)?;
        let settings = self.settings();
        let sign_in = settings.sign_in_for(source, &self.inner.data_dir);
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
    pub async fn hf_add(&self, repo: &str, paths: &[String], token: Option<&str>, dir: Option<PathBuf>) -> crate::Result<hf::Added> {
        let repo = hf::parse_repo(repo)?;
        let ins = self.hf_inspect(&repo.id_with_revision(), token).await?;
        let endpoint = hf::endpoint();
        let base = dir.unwrap_or_else(|| self.settings().download_dir.join("Models")).join(repo.folder_name());
        let headers = hf::auth_headers(token);
        let mut added = hf::Added::default();
        for p in paths {
            let Some(f) = ins.files.iter().find(|f| &f.path == p) else {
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
            if self.find_duplicate(&url).is_some() {
                added.skipped.push(format!("{} (already in the queue)", f.path));
                continue;
            }
            let id = self.add(AddRequest {
                url,
                dir: Some(target),
                file_name: Some(name),
                headers: headers.clone(),
                expected_sha256: f.sha256.clone(),
                source: Some("huggingface".into()),
                ..Default::default()
            })?;
            added.ids.push(id);
            added.bytes += f.size;
        }
        Ok(added)
    }
}

fn store_bytes(st: &State) -> Vec<u8> {
    let store = Store { next_id: st.next_id, tasks: st.tasks.values().map(|e| e.rec.clone()).collect() };
    serde_json::to_vec(&store).expect("serialize store")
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
        let data = std::path::Path::new("/data");
        let s = Settings { media_sign_in: firefox.clone(), ..Default::default() };
        assert_eq!(s.sign_in_for(Some(ASSISTANT_SOURCE), data), SignIn::Off);
        for source in [None, Some("manual"), Some("clipboard"), Some("cli"), Some("chrome")] {
            assert_eq!(s.sign_in_for(source, data), firefox, "{source:?}");
        }
        assert_eq!(Settings::default().sign_in_for(Some("manual"), data), SignIn::Off, "off unless turned on");
        let shared = Settings { media_sign_in: SignIn::Extension { file: Default::default() }, ..Default::default() };
        assert_eq!(shared.sign_in_for(Some(ASSISTANT_SOURCE), data), SignIn::Off);
        assert_eq!(shared.sign_in_for(Some("manual"), data), SignIn::Extension { file: crate::media::shared_cookies_file(data) });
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

    fn cookie(domain: &str, name: &str, value: &str) -> crate::media::SharedCookie {
        crate::media::SharedCookie {
            domain: domain.into(),
            host_only: false,
            path: "/".into(),
            secure: true,
            http_only: false,
            expires: Some(1_900_000_000.0),
            name: name.into(),
            value: value.into(),
        }
    }

    #[tokio::test]
    async fn the_extension_sign_in_is_kept_only_while_chosen_and_signed_in() {
        use super::SignIn;
        let dir = std::env::temp_dir().join(format!("devidm-shared-sign-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let m = super::Manager::open(&dir).unwrap();
        let file = crate::media::shared_cookies_file(&dir);
        let signed_in = [cookie(".youtube.com", "SAPISID", "abc/def"), cookie(".youtube.com", "PREF", "f6=4")];

        // Not chosen in Settings: nothing is written.
        let e = m.store_shared_sign_in("chrome", &signed_in).unwrap_err();
        assert!(e.contains("Settings › Video sign-in"), "{e}");
        assert!(!file.exists() && m.shared_sign_in().is_none());

        // Chosen, before anything was shared: saved, and a download explains what is missing.
        let mut s = m.settings();
        s.media_sign_in = SignIn::Extension { file: "C:/somewhere/else.txt".into() };
        m.set_settings(s.clone()).unwrap();
        assert_eq!(m.settings().media_sign_in, SignIn::Extension { file: Default::default() }, "a path from outside is never kept");
        let saved = std::fs::read_to_string(dir.join("settings.json")).unwrap();
        assert!(saved.contains(r#""kind": "extension""#) && !saved.contains("else.txt"), "{saved}");
        let used = m.settings().sign_in_for(Some("manual"), &dir);
        assert!(used.validate().unwrap_err().contains("Share my YouTube sign-in"));

        let info = m.store_shared_sign_in("edge", &signed_in).unwrap();
        assert_eq!((info.browser.as_str(), info.cookies), ("edge", 2));
        assert_eq!(m.shared_sign_in(), Some(info));
        assert!(used.validate().is_ok());
        assert!(std::fs::read_to_string(&file).unwrap().contains("\tSAPISID\tabc/def\n"));
        assert_eq!(m.store_shared_sign_in("Edge <b>", &signed_in).unwrap().browser, "browser", "names are not taken as given");

        // Cookies for another site are refused and leave the kept sign-in alone.
        let e = m.store_shared_sign_in("chrome", &[cookie(".google.com", "SAPISID", "x")]).unwrap_err();
        assert!(e.contains("other than YouTube"), "{e}");
        assert!(file.exists());

        // Signed out in the browser: Devidm forgets the sign-in too.
        let e = m.store_shared_sign_in("chrome", &[cookie(".youtube.com", "PREF", "f6=4")]).unwrap_err();
        assert!(e.contains("isn't signed in"), "{e}");
        assert!(!file.exists() && m.shared_sign_in().is_none());

        // Choosing something else deletes it.
        m.store_shared_sign_in("chrome", &signed_in).unwrap();
        s.media_sign_in = SignIn::Off;
        m.set_settings(s).unwrap();
        assert!(!file.exists() && m.shared_sign_in().is_none());
        m.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
