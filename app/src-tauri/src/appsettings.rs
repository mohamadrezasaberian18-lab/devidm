//! Desktop-shell preferences (engine settings live in devidm_engine::Settings).

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// "dark" | "light" | "system"
    pub theme: String,
    pub close_to_tray: bool,
    pub notify_on_complete: bool,
    /// Show the add dialog for downloads handed over by the browser instead of starting at once.
    pub confirm_browser_downloads: bool,
    /// Offer to download links copied to the clipboard (the clipboard is never read when off).
    pub clipboard_monitor: bool,
    /// One-shot action when the queue empties: "none" | "notify" | "sleep" | "hibernate" | "shutdown".
    pub after_completion: String,
    pub schedule: Schedule,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    pub enabled: bool,
    /// "HH:MM" local time to resume all paused/queued downloads.
    pub start: String,
    /// "HH:MM" local time to pause all downloads ("" = never).
    pub stop: String,
}

impl Default for Schedule {
    fn default() -> Self {
        Self { enabled: false, start: "02:00".into(), stop: "07:00".into() }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: "dark".into(),
            close_to_tray: true,
            notify_on_complete: true,
            confirm_browser_downloads: false,
            clipboard_monitor: true,
            after_completion: "none".into(),
            schedule: Schedule::default(),
        }
    }
}

impl AppSettings {
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join("app-settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).expect("serialize");
        devidm_engine::fsutil::atomic_write(&dir.join("app-settings.json"), &bytes)
    }
}
