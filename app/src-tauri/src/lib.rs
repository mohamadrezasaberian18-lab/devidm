mod appsettings;
mod browser;
mod ipc;

use appsettings::AppSettings;
use devidm_engine::{AddRequest, Event, Manager, Settings, TaskDetail, TaskStatus, TaskView};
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
}

type Res<T> = Result<T, String>;

// ---------------------------------------------------------------- commands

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
    app: AppSettings,
}

#[tauri::command]
async fn get_settings(s: State<'_, AppState>) -> Res<AllSettings> {
    Ok(AllSettings { engine: s.manager.settings(), app: s.app_settings.lock().unwrap().clone() })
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

fn task_path(s: &AppState, id: u64) -> Res<(PathBuf, TaskView)> {
    let t = s.manager.list().into_iter().find(|t| t.id == id).ok_or("task not found")?;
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
    let t = s.manager.list().into_iter().find(|t| t.id == id).ok_or("task not found")?;
    reveal(t.path.as_deref().filter(|p| p.exists()), &t.dir)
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
            let (done, total): (u64, u64) = tasks
                .iter()
                .filter_map(|t| t.total.map(|tot| (t.downloaded, tot)))
                .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
            if let Some(w) = app.get_webview_window("main") {
                let progress = if total > 0 { Some(done * 100 / total) } else { None };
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
        Event::QueueIdle => {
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
            if action != "none" {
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
            let now = chrono::Local::now().format("%H:%M").to_string();
            let key = format!("{now}");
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
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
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
            });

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
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(_) => break,
                        }
                    }
                });
            }

            // Browser hand-off over the authenticated local pipe.
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(ipc::serve(token, move |req| {
                    let state = handle.state::<AppState>();
                    match req.cmd.as_str() {
                        "ping" => ipc::IpcResponse::ok(None),
                        "show" => {
                            show_main(&handle);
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
                                show_main(&handle);
                                let _ = handle.emit("devidm://prompt-add", serde_json::json!({
                                    "url": add.url, "file_name": add.file_name, "headers": add.headers, "source": add.source
                                }));
                                ipc::IpcResponse::ok(None)
                            } else {
                                match state.manager.add(add) {
                                    Ok(id) => ipc::IpcResponse::ok(Some(id)),
                                    Err(e) => ipc::IpcResponse::err(e.to_string()),
                                }
                            }
                        }
                        _ => ipc::IpcResponse::err("unknown command"),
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
            list_tasks,
            task_detail,
            add_download,
            pause_task,
            resume_task,
            pause_all,
            resume_all,
            remove_task,
            clear_completed,
            refresh_url,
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
        .run(tauri::generate_context!())
        .expect("error while running Devidm");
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
