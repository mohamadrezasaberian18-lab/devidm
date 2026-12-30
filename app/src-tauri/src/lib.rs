mod appsettings;
mod browser;
mod clipboard;
mod ipc;
mod updates;

use appsettings::AppSettings;
use devidm_engine::{AddRequest, BatchResult, Event, GroupTarget, Manager, Settings, TaskAction, TaskDetail, TaskStatus, TaskView};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::window::{ProgressBarState, ProgressBarStatus};
use tauri::{AppHandle, Emitter, Manager as _, State, WindowEvent};
use tauri_plugin_notification::NotificationExt;

struct AppState {
    manager: Manager,
    data_dir: PathBuf,
    app_settings: Mutex<AppSettings>,
    quitting: std::sync::atomic::AtomicBool,
    clip: clipboard::ClipState,
    prompts: Mutex<Vec<serde_json::Value>>,
}

type Res<T> = Result<T, String>;

// ---------------------------------------------------------------- commands

// A browser can launch the app and submit links before the WebView has finished
// loading. Keep requests until the main window drains them on startup or on a signal.
fn prompt_add(app: &AppHandle, payload: serde_json::Value) {
    app.state::<AppState>().prompts.lock().unwrap().push(payload);
    show_main(app);
    let _ = app.emit_to("main", "devidm://prompt-add", ());
}

#[tauri::command]
async fn take_add_prompts(s: State<'_, AppState>) -> Res<Vec<serde_json::Value>> {
    Ok(std::mem::take(&mut *s.prompts.lock().unwrap()))
}

#[tauri::command]
async fn list_tasks(s: State<'_, AppState>) -> Res<Vec<TaskView>> {
    Ok(s.manager.list())
}

#[tauri::command]
async fn task_detail(s: State<'_, AppState>, id: u64) -> Res<Option<TaskDetail>> {
    Ok(s.manager.detail(id))
}

#[tauri::command]
async fn add_download(s: State<'_, AppState>, req: AddRequest) -> Res<u64> {
    s.manager.add(req).map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_downloads(s: State<'_, AppState>, requests: Vec<AddRequest>, group: Option<GroupTarget>) -> Res<BatchResult> {
    s.manager.add_batch(requests, group).map_err(|e| e.to_string())
}

#[tauri::command]
async fn group_tasks(s: State<'_, AppState>, ids: Vec<u64>, group: Option<GroupTarget>) -> Res<()> {
    s.manager.group_tasks(&ids, group).map_err(|e| e.to_string())
}

#[tauri::command]
async fn rename_group(s: State<'_, AppState>, id: u64, name: String) -> Res<()> {
    s.manager.rename_group(id, name).map_err(|e| e.to_string())
}

#[tauri::command]
async fn manage_tasks(s: State<'_, AppState>, ids: Vec<u64>, action: TaskAction) -> Res<()> {
    // Bulk removal always keeps completed files.
    s.manager.manage_tasks(&ids, action);
    Ok(())
}

#[tauri::command]
async fn pause_task(s: State<'_, AppState>, id: u64) -> Res<()> {
    s.manager.pause(id);
    Ok(())
}

#[tauri::command]
async fn resume_task(s: State<'_, AppState>, id: u64) -> Res<()> {
    s.manager.resume(id);
    Ok(())
}

#[tauri::command]
async fn pause_all(s: State<'_, AppState>) -> Res<()> {
    s.manager.pause_all();
    Ok(())
}

#[tauri::command]
async fn resume_all(s: State<'_, AppState>) -> Res<()> {
    s.manager.resume_all();
    Ok(())
}

#[tauri::command]
async fn remove_task(s: State<'_, AppState>, id: u64, delete_file: bool) -> Res<()> {
    s.manager.remove(id, delete_file);
    Ok(())
}

#[tauri::command]
async fn clear_completed(s: State<'_, AppState>) -> Res<()> {
    s.manager.clear_completed();
    Ok(())
}

#[tauri::command]
async fn refresh_url(s: State<'_, AppState>, id: u64, url: String) -> Res<()> {
    s.manager.refresh_url(id, &url).map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_task_limits(s: State<'_, AppState>, id: u64, speed_limit_kbps: Option<u64>, connections: Option<usize>) -> Res<()> {
    s.manager.set_task_limits(id, speed_limit_kbps, connections);
    Ok(())
}

#[derive(Serialize)]
struct AllSettings {
    engine: Settings,
    defaults: Settings,
    app: AppSettings,
}

#[tauri::command]
async fn get_settings(s: State<'_, AppState>) -> Res<AllSettings> {
    Ok(AllSettings {
        engine: s.manager.settings(),
        defaults: Settings::default(),
        app: s.app_settings.lock().unwrap().clone(),
    })
}

#[tauri::command]
async fn save_settings(s: State<'_, AppState>, engine: Settings, app: AppSettings) -> Res<()> {
    s.manager.set_settings(engine).map_err(|e| e.to_string())?;
    app.save(&s.data_dir).map_err(|e| e.to_string())?;
    *s.app_settings.lock().unwrap() = app;
    Ok(())
}

#[tauri::command]
async fn set_after_completion(s: State<'_, AppState>, action: String) -> Res<()> {
    let allowed = ["none", "notify", "sleep", "hibernate", "shutdown"];
    if !allowed.contains(&action.as_str()) {
        return Err("unknown action".into());
    }
    let mut a = s.app_settings.lock().unwrap();
    a.after_completion = action;
    a.save(&s.data_dir).map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct MediaToolsStatus {
    yt_dlp: bool,
    ffmpeg: bool,
    js_runtime: Option<String>,
    can_install: bool,
}

#[tauri::command]
fn media_tools_status(s: State<'_, AppState>) -> MediaToolsStatus {
    let t = s.manager.media_tools();
    MediaToolsStatus {
        yt_dlp: t.yt_dlp.is_some(),
        ffmpeg: t.ffmpeg.is_some() && t.ffprobe.is_some(),
        js_runtime: t.js_runtime.map(|(n, _)| n),
        can_install: cfg!(windows),
    }
}

/// Ask yt-dlp what a link offers. Nothing is downloaded.
#[tauri::command]
async fn media_inspect(s: State<'_, AppState>, url: String, playlist: bool) -> Res<devidm_engine::media::MediaInfo> {
    s.manager.media_inspect(&url, playlist, Some("manual")).await.map_err(|e| e.to_string())
}

/// List a Hugging Face repository's files and the choices it offers. The token is optional, used
/// for this request only, and sent only to huggingface.co.
#[tauri::command]
async fn hf_inspect(s: State<'_, AppState>, repo: String, token: Option<String>) -> Res<devidm_engine::hf::Inspection> {
    s.manager.hf_inspect(&repo, token.as_deref()).await.map_err(|e| e.to_string())
}

/// Queue the chosen files of a Hugging Face repository.
#[tauri::command]
async fn hf_add(s: State<'_, AppState>, repo: String, paths: Vec<String>, token: Option<String>, dir: Option<String>, start_paused: Option<bool>) -> Res<devidm_engine::hf::Added> {
    let dir = dir.map(|d| d.trim().to_string()).filter(|d| !d.is_empty()).map(std::path::PathBuf::from);
    s.manager.hf_add_with_options(&repo, &paths, token.as_deref(), dir, start_paused.unwrap_or(false)).await.map_err(|e| e.to_string())
}

/// One tool install at a time: two would write the same files.
static TOOLS_INSTALLING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct InstallGuard;
impl Drop for InstallGuard {
    fn drop(&mut self) {
        TOOLS_INSTALLING.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Download/update yt-dlp, FFmpeg and Deno into Devidm's data folder (checksum-verified).
#[tauri::command]
async fn media_install_tools(app: AppHandle, s: State<'_, AppState>) -> Res<()> {
    if TOOLS_INSTALLING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Err("The video tools are already being installed.".into());
    }
    let _guard = InstallGuard;
    let settings = s.manager.settings();
    let client = devidm_engine::build_client(&devidm_engine::ClientOptions {
        user_agent: settings.user_agent,
        proxy: settings.proxy,
        ipv4_only: settings.ipv4_only,
        ..Default::default()
    })
    .map_err(|e| e.to_string())?;
    let handle = app.clone();
    let progress: devidm_engine::mediatools::ProgressFn = std::sync::Arc::new(move |step, done, total| {
        let _ = handle.emit("devidm://media-tools", serde_json::json!({ "step": step, "done": done, "total": total }));
    });
    devidm_engine::mediatools::install(&client, s.manager.data_dir(), progress)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The link the clipboard prompt is currently offering, if any.
#[tauri::command]
fn clip_pending(s: State<'_, AppState>) -> Option<clipboard::Hit> {
    s.clip.pending.lock().unwrap().clone()
}

/// The UI is about to put this link on the clipboard itself ("Copy link"); never offer it back.
#[tauri::command]
fn clip_suppress(s: State<'_, AppState>, url: String) {
    s.clip.first_sighting(&url);
}

/// Answer the clipboard prompt: "now" starts the download, "queue" adds it paused (starts on
/// Resume all or at the schedule), anything else dismisses it.
#[tauri::command]
async fn clip_action(app: AppHandle, s: State<'_, AppState>, action: String) -> Res<()> {
    let hit = s.clip.pending.lock().unwrap().take();
    if let Some(w) = app.get_webview_window("clip") {
        let _ = w.destroy();
    }
    let Some(hit) = hit else { return Ok(()) };
    if action == "options" {
        // Video links: open the Add dialog with the quality choices already being fetched.
        prompt_add(&app, serde_json::json!({ "url": hit.url, "media_hint": true, "source": "clipboard" }));
        return Ok(());
    }
    if !matches!(action.as_str(), "now" | "queue") || hit.kind != clipboard::Kind::File {
        return Ok(());
    }
    s.manager
        .add_batch(vec![AddRequest {
            url: hit.url, source: Some("clipboard".into()), start_paused: action == "queue", ..Default::default()
        }], None)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn task_path(s: &AppState, id: u64) -> Res<(PathBuf, TaskView)> {
    let t = s.manager.task(id).ok_or("task not found")?;
    let p = t.path.clone().ok_or("file not created yet")?;
    Ok((p, t))
}

/// Opens a finished file with its default program. Executables require `confirmed`,
/// which the UI sets only after an explicit warning dialog. Nothing is ever auto-run.
#[tauri::command]
async fn open_file(s: State<'_, AppState>, id: u64, confirmed: bool) -> Res<()> {
    let (p, t) = task_path(&s, id)?;
    if t.status != TaskStatus::Completed {
        return Err("download is not complete".into());
    }
    if t.executable && !confirmed {
        return Err("confirmation required".into());
    }
    if !p.exists() {
        return Err("the file was moved or deleted".into());
    }
    open_with_shell(&p)
}

#[tauri::command]
async fn show_in_folder(s: State<'_, AppState>, id: u64) -> Res<()> {
    let t = s.manager.task(id).ok_or("task not found")?;
    let file = t.path.as_deref().filter(|p| p.exists() && t.status == TaskStatus::Completed);
    if file.is_none() {
        std::fs::create_dir_all(&t.dir).map_err(|e| e.to_string())?;
    }
    reveal(file, &t.dir)
}

#[tauri::command]
async fn open_download_folder(s: State<'_, AppState>) -> Res<()> {
    let dir = s.manager.settings().download_dir;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    reveal(None, &dir)
}

#[cfg(windows)]
fn open_with_shell(p: &std::path::Path) -> Res<()> {
    std::process::Command::new("explorer.exe").arg(p).spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(windows)]
fn reveal(file: Option<&std::path::Path>, dir: &std::path::Path) -> Res<()> {
    use std::os::windows::process::CommandExt;
    let mut c = std::process::Command::new("explorer.exe");
    match file {
        // Paths cannot contain '"' on Windows, so quoting is safe here.
        Some(f) => c.raw_arg(format!("/select,\"{}\"", f.display())),
        None => c.arg(dir),
    };
    c.spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn open_with_shell(p: &std::path::Path) -> Res<()> {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(opener).arg(p).spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn reveal(file: Option<&std::path::Path>, dir: &std::path::Path) -> Res<()> {
    open_with_shell(file.and_then(|f| f.parent()).unwrap_or(dir))
}

#[tauri::command]
async fn browser_status(app: AppHandle) -> Res<browser::BrowserStatus> {
    Ok(browser::status(extension_dir(&app)))
}

#[tauri::command]
async fn register_browser(app: AppHandle, s: State<'_, AppState>) -> Res<browser::BrowserStatus> {
    browser::register(&s.data_dir)?;
    Ok(browser::status(extension_dir(&app)))
}

#[tauri::command]
async fn open_extension_folder(app: AppHandle) -> Res<()> {
    let d = extension_dir(&app).ok_or("extension folder not found")?;
    reveal(None, &d)
}

#[tauri::command]
fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn extension_dir(app: &AppHandle) -> Option<PathBuf> {
    let p = app.path().resource_dir().ok()?.join("extension");
    if p.exists() {
        return Some(p);
    }
    // dev builds: repo checkout
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extension");
    dev.exists().then(|| dev.canonicalize().unwrap_or(dev))
}

// ---------------------------------------------------------------- helpers

fn load_or_create_token(dir: &std::path::Path) -> String {
    let p = dir.join("ipc.token");
    if let Ok(t) = std::fs::read_to_string(&p) {
        if t.trim().len() == 64 {
            return t.trim().to_string();
        }
    }
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf).expect("OS RNG");
    let t = hex::encode(buf);
    let _ = devidm_engine::fsutil::atomic_write(&p, t.as_bytes());
    t
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn human_speed(b: u64) -> String {
    let b = b as f64;
    if b >= 1024.0 * 1024.0 {
        format!("{:.1} MB/s", b / 1024.0 / 1024.0)
    } else {
        format!("{:.0} KB/s", b / 1024.0)
    }
}

fn run_after_completion(action: &str) {
    #[cfg(windows)]
    {
        let mut cmd = std::process::Command::new(match action {
            "shutdown" | "hibernate" => "shutdown.exe",
            "sleep" => "rundll32.exe",
            _ => return,
        });
        match action {
            // 60 s grace period; the user can cancel with `shutdown /a`.
            "shutdown" => cmd.args(["/s", "/t", "60", "/c", "Devidm finished all downloads. Shutting down in 60 seconds."]),
            "hibernate" => cmd.args(["/h"]),
            "sleep" => cmd.args(["powrprof.dll,SetSuspendState", "0,1,0"]),
            _ => return,
        };
        let _ = cmd.spawn();
    }
    #[cfg(not(windows))]
    let _ = action;
}

fn handle_engine_event(app: &AppHandle, ev: &Event) {
    let state = app.state::<AppState>();
    match ev {
        Event::Tick { tasks, total_speed } => {
            let (done, total): (u128, u128) = tasks
                .iter()
                .filter_map(|t| t.total.map(|tot| (t.downloaded as u128, tot as u128)))
                .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
            if let Some(w) = app.get_webview_window("main") {
                let progress = (done * 100).checked_div(total).map(|p| p.min(100) as u64);
                let _ = w.set_progress_bar(ProgressBarState {
                    status: Some(if progress.is_some() { ProgressBarStatus::Normal } else { ProgressBarStatus::Indeterminate }),
                    progress,
                });
            }
            if let Some(tray) = app.tray_by_id("main") {
                let _ = tray.set_tooltip(Some(format!("Devidm — {} active · {}", tasks.len(), human_speed(*total_speed))));
            }
        }
        Event::Completed { task } => {
            if state.app_settings.lock().unwrap().notify_on_complete {
                let _ = app.notification().builder().title("Download complete").body(&task.name).show();
            }
        }
        Event::Failed { task } => {
            let _ = app
                .notification()
                .builder()
                .title("Download failed")
                .body(format!("{} — {}", task.name, task.error.clone().unwrap_or_default()))
                .show();
        }
        Event::QueueIdle { completed } => {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_progress_bar(ProgressBarState { status: Some(ProgressBarStatus::None), progress: None });
            }
            if let Some(tray) = app.tray_by_id("main") {
                let _ = tray.set_tooltip(Some("Devidm"));
            }
            let action = {
                let mut a = state.app_settings.lock().unwrap();
                let action = std::mem::replace(&mut a.after_completion, "none".into()); // one-shot
                let _ = a.save(&state.data_dir);
                action
            };
            if *completed && action != "none" && !state.manager.has_active() {
                let _ = app.notification().builder().title("All downloads finished").body(match action.as_str() {
                    "shutdown" => "Shutting down in 60 seconds (run `shutdown /a` to cancel).",
                    "hibernate" => "Hibernating now.",
                    "sleep" => "Going to sleep now.",
                    _ => "Devidm queue is empty.",
                }).show();
                run_after_completion(&action);
            }
        }
        _ => {}
    }
}

fn spawn_scheduler(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last_fired = String::new();
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(20)).await;
            let state = app.state::<AppState>();
            let sched = state.app_settings.lock().unwrap().schedule.clone();
            if !sched.enabled {
                continue;
            }
            // A schedule with no stop time still needs to fire on the following day.
            let local = chrono::Local::now();
            let now = local.format("%H:%M").to_string();
            let key = local.format("%F %H:%M").to_string();
            if key == last_fired {
                continue;
            }
            if now == sched.start {
                state.manager.resume_all();
                last_fired = key;
            } else if !sched.stop.is_empty() && now == sched.stop {
                state.manager.pause_all();
                last_fired = key;
            }
        }
    });
}

// ---------------------------------------------------------------- entry

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app)))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updates::UpdateState::default())
        .setup(|app| {
            // DEVIDM_DATA_DIR keeps tests and portable setups away from the normal data folder.
            let data_dir = match std::env::var_os("DEVIDM_DATA_DIR") {
                Some(d) if !d.is_empty() => PathBuf::from(d),
                _ => app.path().app_data_dir()?,
            };
            std::fs::create_dir_all(&data_dir)?;
            let manager = tauri::async_runtime::block_on(async { Manager::open(&data_dir) })
                .map_err(|e| Box::<dyn std::error::Error>::from(e.to_string()))?;
            let app_settings = AppSettings::load(&data_dir);
            let token = load_or_create_token(&data_dir);
            app.manage(AppState {
                manager: manager.clone(),
                data_dir: data_dir.clone(),
                app_settings: Mutex::new(app_settings),
                quitting: false.into(),
                clip: clipboard::ClipState::new(),
                prompts: Mutex::new(Vec::new()),
            });
            clipboard::spawn(app.handle().clone());

            // Forward engine events to the UI and the shell (taskbar, tray, notifications).
            {
                let handle = app.handle().clone();
                let mut rx = manager.subscribe();
                tauri::async_runtime::spawn(async move {
                    loop {
                        match rx.recv().await {
                            Ok(ev) => {
                                handle_engine_event(&handle, &ev);
                                let _ = handle.emit("devidm://event", &ev);
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                // Recover the full list if many short downloads completed between frames.
                                let tasks = handle.state::<AppState>().manager.list();
                                let _ = handle.emit("devidm://event", Event::Snapshot { tasks });
                            }
                            Err(_) => break,
                        }
                    }
                });
            }

            // Browser hand-off over the authenticated local pipe.
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(ipc::serve(token, move |req| {
                    let handle = handle.clone();
                    async move {
                    let state = handle.state::<AppState>();
                    match req.cmd.as_str() {
                        "ping" => ipc::IpcResponse::ok(None),
                        // Control channel for the CLI and the MCP server. The browser's native host
                        // never forwards this command, so the extension cannot reach it.
                        "ctl" => {
                            let manager = state.manager.clone();
                            let op = req.op.clone().unwrap_or_default();
                            let args = req.args.clone().unwrap_or(serde_json::Value::Null);
                            match devidm_engine::control::handle(&manager, &op, &args).await {
                                Ok(v) => ipc::IpcResponse::data(v),
                                Err(e) => ipc::IpcResponse::err(e),
                            }
                        }
                        "show" => {
                            show_main(&handle);
                            ipc::IpcResponse::ok(None)
                        }
                        "review" => {
                            let links = match ipc::review_links(&req.urls) {
                                Ok(v) => v,
                                Err(e) => return ipc::IpcResponse::err(e),
                            };
                            prompt_add(&handle, serde_json::json!({ "url": links, "source": "browser" }));
                            ipc::IpcResponse::ok(None)
                        }
                        "add" => {
                            let Some(url) = req.url.clone() else { return ipc::IpcResponse::err("missing url") };
                            let mut headers = Vec::new();
                            if let Some(r) = req.referrer.filter(|r| r.starts_with("http")) {
                                headers.push(("Referer".to_string(), r));
                            }
                            if let Some(c) = req.cookies.filter(|c| !c.is_empty()) {
                                headers.push(("Cookie".to_string(), c));
                            }
                            if let Some(ua) = req.user_agent.filter(|u| !u.is_empty()) {
                                headers.push(("User-Agent".to_string(), ua));
                            }
                            let add = AddRequest {
                                url,
                                file_name: req.filename.filter(|f| !f.is_empty()),
                                headers,
                                source: Some(req.browser.unwrap_or_else(|| "browser".into())),
                                ..Default::default()
                            };
                            if state.app_settings.lock().unwrap().confirm_browser_downloads {
                                if let Some(existing) = state.manager.find_duplicate(&add.url) {
                                    return ipc::IpcResponse::ok(Some(existing.id));
                                }
                                prompt_add(&handle, serde_json::json!({
                                    "url": add.url, "file_name": add.file_name, "headers": add.headers, "source": add.source
                                }));
                                ipc::IpcResponse::ok(None)
                            } else {
                                match state.manager.add_batch(vec![add], None) {
                                    Ok(batch) => ipc::IpcResponse::ok(batch.ids.first().or(batch.skipped.first()).copied()),
                                    Err(e) => ipc::IpcResponse::err(e.to_string()),
                                }
                            }
                        }
                        _ => ipc::IpcResponse::err("unknown command"),
                    }
                    }
                }));
            }

            // System tray.
            let show = MenuItem::with_id(app, "show", "Open Devidm", true, None::<&str>)?;
            let pause = MenuItem::with_id(app, "pause_all", "Pause all", true, None::<&str>)?;
            let resume = MenuItem::with_id(app, "resume_all", "Resume all", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit Devidm", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&show, &sep, &pause, &resume, &sep, &quit])?;
            TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().cloned().expect("icon"))
                .tooltip("Devidm")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| {
                    let state = app.state::<AppState>();
                    match e.id.as_ref() {
                        "show" => show_main(app),
                        "pause_all" => state.manager.pause_all(),
                        "resume_all" => state.manager.resume_all(),
                        "quit" => quit_app(app),
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, e| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        show_main(tray.app_handle());
                    }
                })
                .build(app)?;

            spawn_scheduler(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Only the main window hides to the tray / quits; helper windows (the clipboard
                // prompt) close normally.
                if window.label() != "main" {
                    return;
                }
                let app = window.app_handle();
                let state = app.state::<AppState>();
                if state.quitting.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                if state.app_settings.lock().unwrap().close_to_tray {
                    api.prevent_close();
                    let _ = window.hide();
                } else {
                    api.prevent_close();
                    quit_app(app);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            updates::check_update,
            updates::install_update,
            #[cfg(debug_assertions)]
            updates::verify_update_only,
            list_tasks,
            take_add_prompts,
            task_detail,
            add_download,
            add_downloads,
            group_tasks,
            rename_group,
            manage_tasks,
            pause_task,
            resume_task,
            pause_all,
            resume_all,
            remove_task,
            clear_completed,
            refresh_url,
            clip_pending,
            clip_action,
            clip_suppress,
            media_tools_status,
            media_inspect,
            media_install_tools,
            hf_inspect,
            hf_add,
            set_task_limits,
            get_settings,
            save_settings,
            set_after_completion,
            open_file,
            show_in_folder,
            open_download_folder,
            browser_status,
            register_browser,
            open_extension_folder,
            app_version
        ])
        .run(context())
        .expect("error while running Devidm");
}

/// App context. In debug builds only, DEVIDM_DEBUG_PORT opens WebView2's remote-debugging port so
/// UI tests can drive the real window. Release builds never contain this code path.
fn context() -> tauri::Context {
    #[allow(unused_mut)]
    let mut ctx = tauri::generate_context!();
    #[cfg(debug_assertions)]
    if let Some(args) = debug_browser_args() {
        for w in ctx.config_mut().app.windows.iter_mut() {
            w.additional_browser_args = Some(args.clone());
        }
    }
    ctx
}

/// Browser arguments for UI tests (debug builds only). Every window that shares the WebView2
/// profile must use the same arguments, so helper windows read this too.
pub(crate) fn debug_browser_args() -> Option<String> {
    #[cfg(debug_assertions)]
    {
        let port = std::env::var("DEVIDM_DEBUG_PORT").ok().filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))?;
        Some(format!("--remote-debugging-port={port}"))
    }
    #[cfg(not(debug_assertions))]
    None
}

fn quit_app(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.quitting.store(true, std::sync::atomic::Ordering::Relaxed);
    let manager = state.manager.clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        manager.shutdown().await; // flush + checkpoint every active download
        app.exit(0);
    });
}
