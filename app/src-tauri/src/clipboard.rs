//! Clipboard link detection.
//!
//! Privacy model:
//! * Content is read only when Windows reports that the clipboard changed
//!   (`GetClipboardSequenceNumber`), never on a timer.
//! * Clipboards flagged "exclude from monitoring" (password managers set this) are skipped.
//! * Text is parsed in memory. Nothing is logged, stored or sent anywhere; only a hit that
//!   looks like a downloadable link is kept, and only until the prompt is answered.
//! * The whole monitor can be switched off in Settings.

use serde::Serialize;
use std::collections::VecDeque;
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A direct link to a file.
    File,
    /// A page of a video site (needs the media downloader).
    Media,
    /// A BitTorrent magnet link (needs the torrent engine).
    Magnet,
}

impl Kind {
    /// Kinds Devidm can actually download today. Others are recognised but never prompted,
    /// so the prompt never offers something that would fail.
    pub fn supported(self) -> bool {
        matches!(self, Kind::File | Kind::Media)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub url: String,
    pub kind: Kind,
    pub name: String,
    pub host: String,
}

/// Extensions treated as "a file the user probably wants". Deliberately excludes things that are
/// usually web pages in disguise (`.md`, `.txt`, images on page links, scripts on GitHub blobs).
const FILE_EXTS: &[&str] = &[
    "zip", "rar", "7z", "tar", "gz", "bz2", "xz", "zst", "tgz", "cab", "iso", "img", //
    "exe", "msi", "msix", "appx", "apk", "dmg", "pkg", "deb", "rpm", "appimage", //
    "mp4", "mkv", "webm", "avi", "mov", "wmv", "flv", "m4v", "mpg", "mpeg", "3gp", //
    "mp3", "flac", "aac", "m4a", "ogg", "opus", "wav", "wma", //
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "epub", "odt", "ods", //
    "gguf", "safetensors", "onnx", "ckpt", "pt", "pth", "torrent", "whl", "jar",
];

const MAX_LEN: usize = 4096;

/// Decide whether clipboard text is a single downloadable link.
pub fn detect(text: &str) -> Option<Hit> {
    let t = text.trim();
    if t.is_empty() || t.len() > MAX_LEN || t.chars().any(char::is_whitespace) {
        return None; // multi-line or prose: not a lone link
    }
    let lower = t.to_ascii_lowercase();

    if lower.starts_with("magnet:?") {
        if !(lower.contains("xt=urn:btih:") || lower.contains("xt=urn:btmh:")) {
            return None;
        }
        let url = url::Url::parse(t).ok()?;
        let name = url
            .query_pairs()
            .find(|(k, _)| k == "dn")
            .map(|(_, v)| v.into_owned())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "Magnet link".to_string());
        return Some(Hit { url: t.to_string(), kind: Kind::Magnet, name, host: "magnet".into() });
    }

    let url = devidm_engine::probe::parse_url(t).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    if !host.contains('.') && host != "localhost" {
        return None;
    }
    let bare = host.trim_start_matches("www.").trim_start_matches("m.");
    let path = url.path();

    let media = match bare {
        "youtube.com" => path == "/watch" || path.starts_with("/shorts/") || path == "/playlist" || path.starts_with("/live/"),
        "youtu.be" => path.len() > 1,
        "vimeo.com" => path.trim_matches('/').chars().next().is_some_and(|c| c.is_ascii_digit()),
        "dailymotion.com" => path.starts_with("/video/"),
        "twitch.tv" => path.starts_with("/videos/"),
        _ => false,
    };
    if media {
        // Shown in the prompt: "Video from youtube.com" and the address without its scheme.
        let shown = url.to_string();
        let shown = shown.strip_prefix("https://").or_else(|| shown.strip_prefix("http://")).unwrap_or(&shown).to_string();
        return Some(Hit { url: url.to_string(), kind: Kind::Media, name: format!("Video from {bare}"), host: shown });
    }

    let name = devidm_engine::probe::filename_from_url(&url)?;
    let ext = devidm_engine::fsutil::split_ext(&name).1?.to_ascii_lowercase();
    if FILE_EXTS.contains(&ext.as_str()) {
        Some(Hit { url: url.to_string(), kind: Kind::File, name, host })
    } else {
        None
    }
}

/// Prompt bookkeeping shared between the watcher and the prompt window commands.
pub struct ClipState {
    pub pending: Mutex<Option<Hit>>,
    recent: Mutex<VecDeque<String>>,
}

impl ClipState {
    pub fn new() -> Self {
        Self { pending: Mutex::new(None), recent: Mutex::new(VecDeque::new()) }
    }

    /// True the first time a link is seen (and remembers it). The same link copied again
    /// within the last 50 distinct links never prompts twice, whatever the answer was.
    pub fn first_sighting(&self, url: &str) -> bool {
        let mut r = self.recent.lock().unwrap();
        if r.iter().any(|u| u == url) {
            return false;
        }
        r.push_back(url.to_string());
        if r.len() > 50 {
            r.pop_front();
        }
        true
    }
}

// ------------------------------------------------------------------ Windows clipboard

#[cfg(windows)]
pub mod sys {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, SystemParametersInfoW, SPI_GETWORKAREA,
    };

    const CF_UNICODETEXT: u32 = 13;

    pub fn sequence() -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Password managers and similar tools mark secrets with this format; honour it.
    pub fn excluded_from_monitoring() -> bool {
        unsafe {
            let f = RegisterClipboardFormatW(wide("ExcludeClipboardContentFromMonitorProcessing").as_ptr());
            f != 0 && IsClipboardFormatAvailable(f) != 0
        }
    }

    pub fn read_text() -> Option<String> {
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
                return None;
            }
            // Another program may hold the clipboard for a moment.
            let mut opened = false;
            for _ in 0..5 {
                if OpenClipboard(null_mut()) != 0 {
                    opened = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            if !opened {
                return None;
            }
            let mut out = None;
            let h = GetClipboardData(CF_UNICODETEXT);
            if !h.is_null() {
                let p = GlobalLock(h) as *const u16;
                if !p.is_null() {
                    let mut len = 0usize;
                    // Cap the scan: we never accept more than a few KiB anyway.
                    while len < 8192 && *p.add(len) != 0 {
                        len += 1;
                    }
                    out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, len)));
                    GlobalUnlock(h);
                }
            }
            CloseClipboard();
            out
        }
    }

    /// True when the window the user is typing in belongs to Devidm itself (OS truth, not a cached flag).
    pub fn foreground_is_devidm() -> bool {
        unsafe {
            let h = GetForegroundWindow();
            if h.is_null() {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, &mut pid);
            pid == GetCurrentProcessId()
        }
    }

    /// Desktop work area (screen minus taskbar) in physical pixels: (left, top, right, bottom).
    pub fn work_area() -> Option<(i32, i32, i32, i32)> {
        unsafe {
            let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            (SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut r as *mut _ as *mut _, 0) != 0)
                .then_some((r.left, r.top, r.right, r.bottom))
        }
    }
}

// ------------------------------------------------------------------ watcher + prompt window

const PROMPT_W: f64 = 392.0;
const PROMPT_H: f64 = 178.0;

/// Starts the watcher. Windows only; elsewhere it does nothing.
pub fn spawn(app: tauri::AppHandle) {
    #[cfg(windows)]
    tauri::async_runtime::spawn(async move {
        use tauri::Manager as _;
        // DEVIDM_DEBUG_CLIP=1 prints why a clipboard change did not produce a prompt (never the text).
        let debug = std::env::var_os("DEVIDM_DEBUG_CLIP").is_some();
        let why = |m: &str| {
            if debug {
                eprintln!("devidm clipboard: skipped ({m})");
            }
        };
        let mut last_seq = sys::sequence(); // whatever was on the clipboard at launch is not "new"
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            let seq = sys::sequence();
            if seq == last_seq {
                continue;
            }
            last_seq = seq;
            let state = app.state::<crate::AppState>();
            if !state.app_settings.lock().unwrap().clipboard_monitor {
                why("monitor disabled");
                continue;
            }
            if sys::excluded_from_monitoring() {
                why("marked private by the source app");
                continue;
            }
            // Copying from inside Devidm (selecting text in the details drawer) is not a new link.
            if sys::foreground_is_devidm() {
                why("copied while Devidm is the active window");
                continue;
            }
            let Some(text) = sys::read_text() else {
                why("no readable text");
                continue;
            };
            let Some(hit) = detect(&text) else {
                why("not a downloadable link");
                continue;
            };
            if !hit.kind.supported() || state.manager.find_duplicate(&hit.url).is_some() {
                why("unsupported kind or already downloading");
                continue;
            }
            if !state.clip.first_sighting(&hit.url) {
                why("link already offered");
                continue;
            }
            if debug {
                eprintln!("devidm clipboard: showing prompt");
            }
            show_prompt(&app, hit);
        }
    });
    #[cfg(not(windows))]
    let _ = app;
}

fn show_prompt(app: &tauri::AppHandle, hit: Hit) {
    use tauri::{Emitter, Manager};
    let state = app.state::<crate::AppState>();
    *state.clip.pending.lock().unwrap() = Some(hit.clone());
    if app.get_webview_window("clip").is_some() {
        let _ = app.emit_to("clip", "devidm://clip", &hit); // already open: replace its content
        return;
    }
    let scale = app.primary_monitor().ok().flatten().map(|m| m.scale_factor()).unwrap_or(1.0);
    #[cfg(windows)]
    let (x, y) = match sys::work_area() {
        Some((_, _, right, bottom)) => (right as f64 / scale - PROMPT_W - 16.0, bottom as f64 / scale - PROMPT_H - 16.0),
        None => (100.0, 100.0),
    };
    #[cfg(not(windows))]
    let (x, y) = (100.0, 100.0);
    let mut builder = tauri::WebviewWindowBuilder::new(app, "clip", tauri::WebviewUrl::App("prompt.html".into()));
    if let Some(args) = crate::debug_browser_args() {
        builder = builder.additional_browser_args(&args); // same profile => same browser arguments
    }
    let built = builder
        .title("Devidm")
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        // Never takes focus (WS_EX_NOACTIVATE): clicking it must not pull Devidm's main window
        // forward or steal typing focus from the app the user is working in.
        .focused(false)
        .focusable(false)
        .inner_size(PROMPT_W, PROMPT_H)
        .position(x, y)
        .build();
    if let Err(e) = built {
        eprintln!("devidm: could not open the clipboard prompt: {e}");
        *state.clip.pending.lock().unwrap() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_direct_files() {
        let h = detect("https://example.com/files/Setup%20Pro.exe").unwrap();
        assert_eq!(h.kind, Kind::File);
        assert_eq!(h.name, "Setup Pro.exe");
        assert_eq!(h.host, "example.com");
        assert!(detect("  https://cdn.example.com/a/b/movie.MKV?token=abc \n").is_some());
        assert!(detect("https://huggingface.co/x/y/resolve/main/model.Q4_K_M.gguf").is_some());
    }

    #[test]
    fn ignores_ordinary_pages_and_prose() {
        assert!(detect("https://example.com/").is_none());
        assert!(detect("https://github.com/o/r/blob/main/README.md").is_none());
        assert!(detect("https://example.com/article/how-to.html").is_none());
        assert!(detect("check https://example.com/a.zip please").is_none());
        assert!(detect("https://example.com/a.zip\nhttps://example.com/b.zip").is_none());
        assert!(detect("ftp://example.com/a.zip").is_none());
        assert!(detect("C:\\Users\\me\\a.zip").is_none());
        assert!(detect("hunter2").is_none());
        assert!(detect(&format!("https://example.com/{}.zip", "a".repeat(5000))).is_none());
    }

    #[test]
    fn recognises_magnets_and_media() {
        let m = detect("magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=Ubuntu%20ISO").unwrap();
        assert_eq!(m.kind, Kind::Magnet);
        assert_eq!(m.name, "Ubuntu ISO");
        assert!(!m.kind.supported(), "no torrent engine yet, so never prompted");
        assert!(detect("magnet:?dn=no-hash").is_none());
        let v = detect("https://www.youtube.com/watch?v=abc123").unwrap();
        assert_eq!(v.kind, Kind::Media);
        assert!(v.kind.supported());
        assert!(detect("https://www.youtube.com/").is_none());
    }

    #[test]
    fn same_link_prompts_once() {
        let s = ClipState::new();
        assert!(s.first_sighting("https://example.com/a.zip"));
        assert!(!s.first_sighting("https://example.com/a.zip"));
        assert!(s.first_sighting("https://example.com/b.zip"));
    }
}
