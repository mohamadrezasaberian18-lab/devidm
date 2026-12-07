//! Registers the native-messaging host with Chrome, Edge, Brave and Firefox (per-user, HKCU).

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const HOST_NAME: &str = "com.devidm.host";
/// Stable ID derived from the public key embedded in extension/manifest.json.
pub const CHROMIUM_EXTENSION_ID: &str = include_str!("../../../extension/EXTENSION_ID").trim_ascii();
pub const FIREFOX_EXTENSION_ID: &str = "devidm@devidm.app";

const CHROMIUM_KEYS: &[(&str, &str)] = &[
    ("Chrome", r"HKCU\Software\Google\Chrome\NativeMessagingHosts\com.devidm.host"),
    ("Edge", r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts\com.devidm.host"),
    ("Brave", r"HKCU\Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\com.devidm.host"),
    ("Chromium", r"HKCU\Software\Chromium\NativeMessagingHosts\com.devidm.host"),
];
const FIREFOX_KEY: &str = r"HKCU\Software\Mozilla\NativeMessagingHosts\com.devidm.host";

#[derive(Debug, Serialize)]
pub struct BrowserStatus {
    pub host_path: Option<String>,
    pub host_found: bool,
    pub registered: Vec<(String, bool)>,
    pub last_contact: u64,
    pub extension_id: &'static str,
    pub extension_dir: Option<String>,
}

pub fn host_exe() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let p = dir.join(if cfg!(windows) { "devidm-nmh.exe" } else { "devidm-nmh" });
    p.exists().then_some(p)
}

fn reg_has(key: &str) -> bool {
    Command::new("reg").args(["query", key, "/ve"]).output().map(|o| o.status.success()).unwrap_or(false)
}

fn reg_set(key: &str, value: &Path) -> Result<(), String> {
    let out = Command::new("reg")
        .args(["add", key, "/ve", "/t", "REG_SZ", "/f", "/d"])
        .arg(value)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).to_string())
    }
}

pub fn status(extension_dir: Option<PathBuf>) -> BrowserStatus {
    let host = host_exe();
    let mut registered: Vec<(String, bool)> =
        CHROMIUM_KEYS.iter().map(|(n, k)| (n.to_string(), reg_has(k))).collect();
    registered.push(("Firefox".into(), reg_has(FIREFOX_KEY)));
    BrowserStatus {
        host_found: host.is_some(),
        host_path: host.map(|p| p.display().to_string()),
        registered,
        last_contact: crate::ipc::LAST_BROWSER_CONTACT.load(std::sync::atomic::Ordering::Relaxed),
        extension_id: CHROMIUM_EXTENSION_ID,
        extension_dir: extension_dir.map(|p| p.display().to_string()),
    }
}

/// Writes host manifests into the app-data folder and points the browsers' HKCU keys at them.
pub fn register(data_dir: &Path) -> Result<BrowserStatus, String> {
    let host = host_exe().ok_or("devidm-nmh.exe was not found next to Devidm. Reinstall Devidm.")?;
    let dir = data_dir.join("native-host");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let chromium = serde_json::json!({
        "name": HOST_NAME,
        "description": "Devidm browser integration",
        "path": host,
        "type": "stdio",
        "allowed_origins": [format!("chrome-extension://{CHROMIUM_EXTENSION_ID}/")]
    });
    let firefox = serde_json::json!({
        "name": HOST_NAME,
        "description": "Devidm browser integration",
        "path": host,
        "type": "stdio",
        "allowed_extensions": [FIREFOX_EXTENSION_ID]
    });
    let cpath = dir.join("com.devidm.host.chromium.json");
    let fpath = dir.join("com.devidm.host.firefox.json");
    std::fs::write(&cpath, serde_json::to_vec_pretty(&chromium).unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(&fpath, serde_json::to_vec_pretty(&firefox).unwrap()).map_err(|e| e.to_string())?;
    for (_, key) in CHROMIUM_KEYS {
        reg_set(key, &cpath)?;
    }
    reg_set(FIREFOX_KEY, &fpath)?;
    Ok(status(None))
}
