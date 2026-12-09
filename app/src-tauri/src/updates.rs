//! In-app updates. Releases are published on GitHub; every update package is signed with a key only
//! the maintainer holds, and the public half is compiled into the app. An update whose signature does
//! not verify is refused before anything is run. Nothing is installed without the user's click.

use serde::Serialize;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_updater::{Update, UpdaterExt};

#[derive(Default)]
pub struct UpdateState {
    pending: Mutex<Option<Update>>,
}

#[derive(Serialize)]
pub struct UpdateInfo {
    pub current: String,
    pub available: bool,
    pub version: Option<String>,
    pub notes: Option<String>,
    pub date: Option<String>,
}

#[derive(Serialize, Clone)]
struct Progress {
    downloaded: u64,
    total: Option<u64>,
}

fn updater(app: &AppHandle) -> Result<tauri_plugin_updater::Updater, String> {
    #[allow(unused_mut)]
    let mut b = app.updater_builder();
    // Test hook, debug builds only: point at a local feed instead of GitHub.
    #[cfg(debug_assertions)]
    if let Some(u) = std::env::var_os("DEVIDM_UPDATE_URL").and_then(|u| u.into_string().ok()).filter(|u| !u.is_empty()) {
        b = b.endpoints(vec![u.parse().map_err(|e: url::ParseError| e.to_string())?]).map_err(|e| e.to_string())?;
    }
    b.build().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn check_update(app: AppHandle, st: State<'_, UpdateState>) -> Result<UpdateInfo, String> {
    let current = app.package_info().version.to_string();
    let found = updater(&app)?.check().await.map_err(|e| format!("Could not check for updates: {e}"))?;
    let info = UpdateInfo {
        current,
        available: found.is_some(),
        version: found.as_ref().map(|u| u.version.clone()),
        notes: found.as_ref().and_then(|u| u.body.clone()),
        date: found.as_ref().and_then(|u| u.date.map(|d| d.to_string())),
    };
    *st.pending.lock().unwrap() = found;
    Ok(info)
}

/// Download the update the last check found, verify its signature, then hand over to the installer.
/// Active downloads are paused first; they resume on the next start.
#[tauri::command]
pub async fn install_update(app: AppHandle, st: State<'_, UpdateState>, s: State<'_, crate::AppState>) -> Result<(), String> {
    let update = st.pending.lock().unwrap().take().ok_or("Check for updates first")?;
    let mut got = 0u64;
    let handle = app.clone();
    let bytes = update
        .download(
            move |chunk, total| {
                got += chunk as u64;
                let _ = handle.emit("devidm://update", Progress { downloaded: got, total });
            },
            || {},
        )
        .await
        .map_err(|e| format!("Update download failed or its signature did not verify: {e}"))?;
    s.manager.pause_all();
    s.quitting.store(true, std::sync::atomic::Ordering::SeqCst);
    update.install(bytes).map_err(|e| format!("Could not start the installer: {e}"))?;
    Ok(())
}

/// Debug-only test hook: download and verify without installing.
#[cfg(debug_assertions)]
#[tauri::command]
pub async fn verify_update_only(st: State<'_, UpdateState>) -> Result<usize, String> {
    let update = st.pending.lock().unwrap().take().ok_or("Check for updates first")?;
    let bytes = update.download(|_, _| {}, || {}).await.map_err(|e| e.to_string())?;
    Ok(bytes.len())
}
