//! Video and audio downloads through yt-dlp (with FFmpeg for merging/conversion), run as a
//! supervised child process so media tasks share the queue, pause/resume, history and progress
//! of ordinary downloads.
//!
//! Safety rules enforced here:
//! * The address is always passed after `--`, so it can never be read as an option.
//! * Every user/extension-supplied option is validated against a strict whitelist.
//! * yt-dlp's own config files are ignored (`--ignore-config`).
//! * DRM-protected media is reported and refused; nothing here tries to get around DRM or
//!   access restrictions.

use crate::error::{EngineError, Result};
use crate::job::{JobOutcome, JobShared, Phase};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_util::sync::CancellationToken;

/// What to download and how to post-process it. Stored with the task, so it survives restarts.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MediaSpec {
    /// yt-dlp format selector, e.g. `bv*[height<=1080]+ba/b[height<=1080]`. Empty = best.
    pub format: String,
    /// Extract audio and convert: `mp3`, `m4a`, `opus`, `flac`, `wav`, `aac`, `vorbis` or `best`.
    pub audio_only: Option<String>,
    /// Container when video and audio are merged: `mp4`, `mkv` or `webm`.
    pub container: Option<String>,
    /// Subtitle languages to fetch (e.g. `en`, `de`).
    pub subtitles: Vec<String>,
    pub embed_subtitles: bool,
    pub embed_metadata: bool,
    pub embed_thumbnail: bool,
    pub embed_chapters: bool,
    /// Download the whole playlist instead of just the one video.
    pub playlist: bool,
    /// Cut sponsor / self-promo / intro / outro segments (community SponsorBlock data).
    pub sponsorblock: bool,
    /// Size estimate from inspection, used only to show a progress percentage.
    pub estimated_bytes: Option<u64>,
}

const AUDIO_FORMATS: &[&str] = &["mp3", "m4a", "opus", "flac", "wav", "aac", "vorbis", "best"];
const CONTAINERS: &[&str] = &["mp4", "mkv", "webm"];

impl MediaSpec {
    pub fn validate(&self) -> std::result::Result<(), String> {
        let f = &self.format;
        if f.len() > 300
            || !f.chars().all(|c| c.is_ascii_alphanumeric() || "[]<>=!^$*~+/,().:&|?_-".contains(c))
        {
            return Err("the quality selection is not valid".into());
        }
        if let Some(a) = &self.audio_only {
            if !AUDIO_FORMATS.contains(&a.as_str()) {
                return Err(format!("unsupported audio format: {a}"));
            }
        }
        if let Some(c) = &self.container {
            if !CONTAINERS.contains(&c.as_str()) {
                return Err(format!("unsupported container: {c}"));
            }
        }
        if self.subtitles.len() > 12
            || self
                .subtitles
                .iter()
                .any(|l| l.is_empty() || l.len() > 24 || !l.chars().all(|c| c.is_ascii_alphanumeric() || "_.*-".contains(c)))
        {
            return Err("subtitle languages are not valid".into());
        }
        Ok(())
    }
}

// ------------------------------------------------------------------------ tools

/// Where yt-dlp and FFmpeg were found.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Tools {
    pub yt_dlp: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    /// A JavaScript runtime (Deno or Node) that some sites' extractors need.
    pub js_runtime: Option<(String, PathBuf)>,
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn on_path(name: &str) -> Option<PathBuf> {
    let file = exe(name);
    std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(&file)).find(|c| c.is_file()))
}

impl Tools {
    /// Devidm's own copies (`<data>/tools`) win over anything on PATH, so a managed install is
    /// predictable and independent of the rest of the system.
    pub fn locate(data_dir: &Path) -> Tools {
        let dir = tools_dir(data_dir);
        let find = |name: &str| {
            let own = dir.join(exe(name));
            if own.is_file() {
                Some(own)
            } else {
                on_path(name)
            }
        };
        let js_runtime = find("deno")
            .map(|p| ("deno".to_string(), p))
            .or_else(|| find("node").map(|p| ("node".to_string(), p)));
        Tools { yt_dlp: find("yt-dlp"), ffmpeg: find("ffmpeg"), ffprobe: find("ffprobe"), js_runtime }
    }

    pub fn ready(&self) -> bool {
        self.yt_dlp.is_some()
    }
}

pub fn tools_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("tools")
}

// ------------------------------------------------------------------------ arguments

fn push(args: &mut Vec<String>, items: &[&str]) {
    args.extend(items.iter().map(|s| s.to_string()));
}

fn runtime_args(tools: &Tools, args: &mut Vec<String>) {
    if let Some((name, path)) = &tools.js_runtime {
        args.push("--js-runtimes".into());
        args.push(format!("{name}:{}", path.display()));
    }
}

/// Arguments for a download. Pure, so it can be tested without yt-dlp.
pub fn build_args(
    url: &str,
    spec: &MediaSpec,
    dir: &Path,
    temp_dir: &Path,
    tools: &Tools,
    path_file: &Path,
    limit_kbps: u64,
    headers: &[(String, String)],
) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    push(&mut a, &["--ignore-config", "--encoding", "utf-8", "--newline", "--no-colors", "--continue", "--windows-filenames", "--trim-filenames", "180"]);
    push(&mut a, &["--progress-template", "download:DVD|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s"]);
    a.push("--print-to-file".into());
    a.push("after_move:filepath".into());
    a.push(path_file.display().to_string());
    runtime_args(tools, &mut a);

    a.push("-P".into());
    a.push(dir.display().to_string());
    a.push("-P".into());
    a.push(format!("temp:{}", temp_dir.display()));
    a.push("-o".into());
    a.push(
        if spec.playlist {
            "%(playlist_title|Playlist)s/%(playlist_index|0)03d - %(title).150B [%(id)s].%(ext)s"
        } else {
            "%(title).150B [%(id)s].%(ext)s"
        }
        .into(),
    );
    a.push(if spec.playlist { "--yes-playlist" } else { "--no-playlist" }.into());

    if let Some(fmt) = spec.audio_only.as_deref() {
        let f = if spec.format.is_empty() { "ba/b" } else { spec.format.as_str() };
        push(&mut a, &["-f", f, "-x", "--audio-format", fmt, "--audio-quality", "0"]);
    } else {
        let f = if spec.format.is_empty() { "bv*+ba/b" } else { spec.format.as_str() };
        push(&mut a, &["-f", f]);
        if let Some(c) = &spec.container {
            push(&mut a, &["--merge-output-format", c]);
        }
    }
    if !spec.subtitles.is_empty() {
        a.push("--write-subs".into());
        a.push("--sub-langs".into());
        a.push(spec.subtitles.join(","));
        if spec.embed_subtitles {
            a.push("--embed-subs".into());
        }
    }
    if spec.embed_metadata {
        a.push("--embed-metadata".into());
    }
    if spec.embed_thumbnail {
        a.push("--embed-thumbnail".into());
    }
    if spec.embed_chapters {
        a.push("--embed-chapters".into());
    }
    if spec.sponsorblock {
        push(&mut a, &["--sponsorblock-remove", "sponsor,selfpromo,interaction,intro,outro"]);
    }
    if let Some(ff) = &tools.ffmpeg {
        a.push("--ffmpeg-location".into());
        a.push(ff.display().to_string());
    }
    if limit_kbps > 0 {
        a.push("--limit-rate".into());
        a.push(format!("{limit_kbps}K"));
    }
    // Only headers that are safe and useful for fetching a page are forwarded.
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("referer") || k.eq_ignore_ascii_case("user-agent") {
            if !v.contains(['\r', '\n']) && v.len() < 2048 {
                a.push("--add-headers".into());
                a.push(format!("{k}:{v}"));
            }
        }
    }
    a.push("--".into());
    a.push(url.to_string());
    a
}

// ------------------------------------------------------------------------ progress

/// Combines the byte counters of several streams (video file, then audio file) into one total.
#[derive(Default)]
pub struct Progress {
    base: u64,
    last: u64,
}

impl Progress {
    /// A smaller value than before means yt-dlp moved on to the next stream.
    pub fn update(&mut self, current: u64) -> u64 {
        if current < self.last {
            self.base += self.last;
        }
        self.last = current;
        self.base + current
    }
}

/// `DVD|downloaded|total|estimate` → downloaded bytes and (if known) total of this stream.
pub fn parse_progress(line: &str) -> Option<(u64, Option<u64>)> {
    let rest = line.trim().strip_prefix("DVD|")?;
    let mut it = rest.split('|');
    let num = |s: Option<&str>| s.and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| *v >= 0.0).map(|v| v as u64);
    let downloaded = num(it.next())?;
    let total = num(it.next()).or_else(|| num(it.next()));
    Some((downloaded, total))
}

fn is_post_processing(line: &str) -> bool {
    ["[Merger]", "[ExtractAudio]", "[VideoConvertor]", "[VideoRemuxer]", "[Metadata]", "[EmbedThumbnail]", "[EmbedSubtitle]", "[ModifyChapters]", "[SponsorBlock]", "[FixupM3u8]", "[FixupM4a]", "[Fixup"]
        .iter()
        .any(|p| line.starts_with(p))
}

/// Turn yt-dlp's last stderr lines into a clear error. DRM is reported plainly.
pub fn classify_failure(stderr: &[String]) -> EngineError {
    let errors: Vec<&String> = stderr.iter().filter(|l| l.contains("ERROR")).collect();
    let text = if errors.is_empty() { stderr.join(" ") } else { errors.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ") };
    let lower = text.to_ascii_lowercase();
    if lower.contains("drm") {
        return EngineError::Drm;
    }
    // Access checks are explained, never bypassed.
    if lower.contains("not a bot") || lower.contains("confirm you") && lower.contains("sign in") {
        return EngineError::Media(
            "The site is asking this connection to prove it is a person (a bot check). Devidm does not get around access checks. Try again later or from another network.".into(),
        );
    }
    if lower.contains("private video") {
        return EngineError::Media("This video is private, so it can't be downloaded.".into());
    }
    if lower.contains("sign in") || lower.contains("log in") || lower.contains("logged-in") || lower.contains("login required") || lower.contains("members-only") || lower.contains("age-restricted") {
        return EngineError::Media("This video needs you to be signed in (it may be members-only or age-restricted). Devidm can't sign in to sites yet.".into());
    }
    if lower.contains("geo") && lower.contains("restrict") || lower.contains("not available in your country") {
        return EngineError::Media("This video is not available in your region.".into());
    }
    let cleaned = text.replace("ERROR:", "").trim().to_string();
    let msg = if cleaned.is_empty() { "yt-dlp stopped without saying why".to_string() } else { cleaned };
    EngineError::Media(msg.chars().take(600).collect())
}

// ------------------------------------------------------------------------ inspection

#[derive(Debug, Clone, Serialize)]
pub struct Preset {
    pub id: String,
    pub label: String,
    pub format: String,
    pub audio_only: Option<String>,
    pub estimated_bytes: Option<u64>,
    pub hdr: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaInfo {
    pub title: String,
    pub uploader: Option<String>,
    pub duration_secs: Option<u64>,
    pub extractor: String,
    pub webpage_url: String,
    pub is_playlist: bool,
    pub playlist_count: Option<usize>,
    pub presets: Vec<Preset>,
    /// Languages with uploaded (manual) subtitles.
    pub subtitles: Vec<String>,
    pub has_chapters: bool,
    /// True when the site marks the streams as DRM-protected: Devidm will refuse these.
    pub drm: bool,
}

fn height_label(h: u64, fps: f64) -> String {
    let base = match h {
        4320.. => "8K".to_string(),
        2160..=4319 => "4K".to_string(),
        _ => format!("{h}p"),
    };
    if fps > 30.0 { format!("{base}{}", fps.round() as u64) } else { base }
}

fn size_of(f: &Value) -> Option<u64> {
    f.get("filesize").and_then(Value::as_u64).or_else(|| f.get("filesize_approx").and_then(Value::as_u64))
}

fn codec<'a>(f: &'a Value, key: &str) -> Option<&'a str> {
    f.get(key).and_then(Value::as_str)
}

/// A stream that carries video. Some sites (e.g. archive.org) report no codec fields at all, so a
/// format with a height and no explicit `vcodec: none` counts as video.
fn is_video(f: &Value) -> bool {
    let vc = codec(f, "vcodec");
    vc != Some("none") && (vc.is_some() || f.get("height").and_then(Value::as_u64).is_some())
}

/// A stream that is explicitly audio only.
fn is_audio_only(f: &Value) -> bool {
    codec(f, "vcodec") == Some("none") && codec(f, "acodec") != Some("none")
}

/// Quality choices derived from the formats a site actually offers. Never lists a resolution the
/// site does not have.
pub fn presets_from(info: &Value) -> Vec<Preset> {
    let formats: Vec<&Value> = info.get("formats").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default();
    let video: Vec<&Value> = formats.iter().copied().filter(|f| is_video(f)).collect();
    let audio: Vec<&Value> = formats.iter().copied().filter(|f| is_audio_only(f)).collect();
    let best_audio = audio.iter().filter_map(|f| size_of(f)).max();
    let mut out = Vec::new();

    if !video.is_empty() {
        out.push(Preset { id: "best".into(), label: "Best quality".into(), format: "bv*+ba/b".into(), audio_only: None, estimated_bytes: None, hdr: false });
        let mut heights: Vec<u64> = video.iter().filter_map(|f| f.get("height").and_then(Value::as_u64)).collect();
        heights.sort_unstable_by(|a, b| b.cmp(a));
        heights.dedup();
        for h in heights {
            let at: Vec<&&Value> = video.iter().filter(|f| f.get("height").and_then(Value::as_u64) == Some(h)).collect();
            let fps = at.iter().filter_map(|f| f.get("fps").and_then(Value::as_f64)).fold(0.0, f64::max);
            let est = |sel: &dyn Fn(&&&Value) -> bool| {
                at.iter().filter(|f| sel(f)).filter_map(|f| size_of(f)).max().map(|v| v + best_audio.unwrap_or(0))
            };
            let sdr = |f: &&&Value| f.get("dynamic_range").and_then(Value::as_str).map_or(true, |d| d == "SDR");
            out.push(Preset {
                id: format!("h{h}"),
                label: height_label(h, fps),
                format: format!("bv*[height<={h}]+ba/b[height<={h}]"),
                audio_only: None,
                estimated_bytes: est(&|f| sdr(f)).or_else(|| est(&|_| true)),
                hdr: false,
            });
            if at.iter().any(|f| !sdr(&f)) {
                out.push(Preset {
                    id: format!("h{h}-hdr"),
                    label: format!("{} HDR", height_label(h, fps)),
                    format: format!("bv*[height<={h}][dynamic_range!=SDR]+ba/b[height<={h}]"),
                    audio_only: None,
                    estimated_bytes: est(&|f| !sdr(f)),
                    hdr: true,
                });
            }
        }
    }
    if !audio.is_empty() || !video.is_empty() {
        for (id, label, fmt) in [("a-mp3", "Audio only · MP3", "mp3"), ("a-m4a", "Audio only · M4A", "m4a"), ("a-best", "Audio only · original", "best")] {
            out.push(Preset { id: id.into(), label: label.into(), format: "ba/b".into(), audio_only: Some(fmt.into()), estimated_bytes: best_audio, hdr: false });
        }
    }
    out
}

pub fn info_from(v: &Value) -> MediaInfo {
    let is_playlist = v.get("_type").and_then(Value::as_str) == Some("playlist");
    let first = if is_playlist { v.get("entries").and_then(Value::as_array).and_then(|e| e.first()).unwrap_or(v) } else { v };
    let formats_value = if first.get("formats").is_some() { first } else { v };
    let subtitles = {
        let mut langs: Vec<String> = first.get("subtitles").and_then(Value::as_object).map(|o| o.keys().cloned().collect()).unwrap_or_default();
        langs.retain(|l| l != "live_chat");
        langs.sort();
        langs
    };
    let drm = formats_value.get("formats").and_then(Value::as_array).is_some_and(|fs| {
        !fs.is_empty() && fs.iter().all(|f| f.get("has_drm").and_then(Value::as_bool).unwrap_or(false))
    });
    MediaInfo {
        title: v.get("title").and_then(Value::as_str).unwrap_or("Untitled").to_string(),
        uploader: v.get("uploader").or_else(|| v.get("channel")).and_then(Value::as_str).map(str::to_string),
        duration_secs: first.get("duration").and_then(Value::as_f64).map(|d| d as u64),
        extractor: v.get("extractor_key").or_else(|| v.get("extractor")).and_then(Value::as_str).unwrap_or("").to_string(),
        webpage_url: v.get("webpage_url").and_then(Value::as_str).unwrap_or("").to_string(),
        is_playlist,
        playlist_count: v.get("playlist_count").and_then(Value::as_u64).map(|n| n as usize).or_else(|| {
            is_playlist.then(|| v.get("entries").and_then(Value::as_array).map(Vec::len)).flatten()
        }),
        presets: presets_from(formats_value),
        subtitles,
        has_chapters: first.get("chapters").and_then(Value::as_array).is_some_and(|c| !c.is_empty()),
        drm,
    }
}

fn command(path: &Path) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(path);
    c.stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashing up
    c
}

/// Ask yt-dlp what a link offers (without downloading anything).
pub async fn inspect(tools: &Tools, url: &str, playlist: bool) -> Result<MediaInfo> {
    let yt = tools.yt_dlp.as_ref().ok_or(EngineError::MediaToolsMissing)?;
    let mut args: Vec<String> = Vec::new();
    push(&mut args, &["--ignore-config", "--encoding", "utf-8", "--skip-download", "-J", "--no-warnings"]);
    runtime_args(tools, &mut args);
    args.push(if playlist { "--flat-playlist" } else { "--no-playlist" }.into());
    args.push("--".into());
    args.push(url.to_string());
    let out = tokio::time::timeout(Duration::from_secs(90), command(yt).args(&args).output())
        .await
        .map_err(|_| EngineError::Media("the site took too long to answer".into()))??;
    if !out.status.success() {
        let err: Vec<String> = String::from_utf8_lossy(&out.stderr).lines().map(str::to_string).collect();
        return Err(classify_failure(&err));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| EngineError::Media(format!("unreadable answer from yt-dlp: {e}")))?;
    Ok(info_from(&v))
}

// ------------------------------------------------------------------------ running

/// Stop a process and everything it started (yt-dlp launches FFmpeg).
fn kill_tree(pid: Option<u32>) {
    #[cfg(windows)]
    if let Some(pid) = pid {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).creation_flags(0x0800_0000).output();
    }
    #[cfg(not(windows))]
    let _ = pid;
}

#[allow(clippy::too_many_arguments)]
pub async fn run(
    tools: &Tools,
    url: &str,
    spec: &MediaSpec,
    dir: &Path,
    temp_dir: &Path,
    limit_kbps: u64,
    headers: &[(String, String)],
    shared: Arc<JobShared>,
    cancel: CancellationToken,
) -> Result<JobOutcome> {
    spec.validate().map_err(EngineError::Media)?;
    let yt = tools.yt_dlp.as_ref().ok_or(EngineError::MediaToolsMissing)?;
    tokio::fs::create_dir_all(dir).await?;
    let path_file = std::env::temp_dir().join(format!(
        "devidm-{}-{}.paths",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let args = build_args(url, spec, dir, temp_dir, tools, &path_file, limit_kbps, headers);

    shared.set_phase(Phase::Probing);
    if let Some(est) = spec.estimated_bytes {
        shared.total.store(est, std::sync::atomic::Ordering::Relaxed);
    }
    let mut child = command(yt)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| EngineError::Media(format!("could not start yt-dlp: {e}")))?;
    let pid = child.id();
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");

    let tail: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let tail_w = tail.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            let mut t = tail_w.lock().unwrap();
            t.push(l);
            if t.len() > 30 {
                t.remove(0);
            }
        }
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut progress = Progress::default();
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                kill_tree(pid);
                let _ = child.kill().await;
                let _ = std::fs::remove_file(&path_file);
                return Err(EngineError::Cancelled);
            }
            line = lines.next_line() => match line {
                Ok(Some(l)) => {
                    if let Some((done, total)) = parse_progress(&l) {
                        shared.set_phase(Phase::Downloading);
                        let all = progress.update(done);
                        shared.downloaded.store(all, std::sync::atomic::Ordering::Relaxed);
                        // Without a size estimate from inspection, only a single-stream total is reliable.
                        if spec.estimated_bytes.is_none() {
                            if let Some(t) = total.filter(|_| progress_is_first_stream(&progress)) {
                                shared.total.store(t, std::sync::atomic::Ordering::Relaxed);
                            }
                        }
                    } else if is_post_processing(&l) {
                        shared.set_phase(Phase::Finalizing);
                    }
                }
                _ => break,
            }
        }
    }
    let status = child.wait().await?;
    let paths: Vec<PathBuf> = std::fs::read_to_string(&path_file)
        .unwrap_or_default()
        .lines()
        .map(|l| PathBuf::from(l.trim()))
        .filter(|p| p.is_file())
        .collect();
    let _ = std::fs::remove_file(&path_file);
    if !status.success() {
        let t = tail.lock().unwrap().clone();
        return Err(classify_failure(&t));
    }
    let Some(first) = paths.first() else {
        return Err(EngineError::Media("yt-dlp finished but produced no file".into()));
    };
    let size: u64 = paths.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
    // A playlist is reported as its folder; a single video as the file itself.
    let path = if paths.len() > 1 { first.parent().unwrap_or(first).to_path_buf() } else { first.clone() };
    *shared.final_path.lock().unwrap() = Some(path.clone());
    shared.downloaded.store(size, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(temp_dir); // finished: nothing partial is left behind
    Ok(JobOutcome { path, size, sha256: None, checksum_verified: false })
}

fn progress_is_first_stream(p: &Progress) -> bool {
    p.base == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn progress_lines_are_parsed() {
        assert_eq!(parse_progress("DVD|1048576|2097152|NA"), Some((1048576, Some(2097152))));
        assert_eq!(parse_progress("DVD|512|NA|1000000"), Some((512, Some(1000000))));
        assert_eq!(parse_progress("DVD|512|NA|NA"), Some((512, None)));
        assert_eq!(parse_progress("[download] 50%"), None);
        assert_eq!(parse_progress("DVD|abc|1|2"), None);
    }

    #[test]
    fn streams_are_added_up() {
        let mut p = Progress::default();
        assert_eq!(p.update(100), 100);
        assert_eq!(p.update(900), 900);
        assert_eq!(p.update(50), 950); // audio stream started: video's 900 is kept
        assert_eq!(p.update(300), 1200);
    }

    #[test]
    fn address_is_always_after_double_dash() {
        let spec = MediaSpec::default();
        let a = build_args("--exec=calc", &spec, Path::new("D:/dl"), Path::new("D:/dl/.t"), &Tools::default(), Path::new("p.txt"), 0, &[]);
        let i = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(a[i + 1], "--exec=calc");
        assert_eq!(i + 2, a.len(), "nothing may follow the address");
        assert!(a.contains(&"--ignore-config".to_string()));
        assert!(a.contains(&"--no-playlist".to_string()));
    }

    #[test]
    fn options_map_to_arguments() {
        let spec = MediaSpec {
            format: "bv*[height<=1080]+ba/b[height<=1080]".into(),
            container: Some("mkv".into()),
            subtitles: vec!["en".into(), "de".into()],
            embed_subtitles: true,
            embed_metadata: true,
            sponsorblock: true,
            playlist: true,
            ..Default::default()
        };
        spec.validate().unwrap();
        let tools = Tools { ffmpeg: Some(PathBuf::from("C:/t/ffmpeg.exe")), ..Default::default() };
        let a = build_args("https://e.com/v", &spec, Path::new("D:/dl"), Path::new("D:/dl/.t"), &tools, Path::new("p.txt"), 512, &[("Referer".into(), "https://e.com/".into()), ("Cookie".into(), "secret=1".into())]);
        let s = a.join(" ");
        assert!(s.contains("-f bv*[height<=1080]+ba/b[height<=1080]"));
        assert!(s.contains("--merge-output-format mkv"));
        assert!(s.contains("--sub-langs en,de") && s.contains("--embed-subs"));
        assert!(s.contains("--sponsorblock-remove") && s.contains("--yes-playlist"));
        assert!(s.contains("--ffmpeg-location C:/t/ffmpeg.exe") && s.contains("--limit-rate 512K"));
        assert!(s.contains("--add-headers Referer:https://e.com/"));
        assert!(!s.contains("secret=1"), "cookies must never reach the command line");
    }

    #[test]
    fn audio_extraction_arguments() {
        let spec = MediaSpec { audio_only: Some("mp3".into()), ..Default::default() };
        let a = build_args("https://e.com/v", &spec, Path::new("D:/dl"), Path::new("D:/dl/.t"), &Tools::default(), Path::new("p.txt"), 0, &[]).join(" ");
        assert!(a.contains("-x --audio-format mp3"));
        assert!(!a.contains("--merge-output-format"));
    }

    #[test]
    fn hostile_options_are_rejected() {
        let bad = |f: &str| MediaSpec { format: f.into(), ..Default::default() }.validate().is_err();
        assert!(bad("best --exec calc"));
        assert!(bad("bv*;calc"));
        assert!(bad("a b"));
        assert!(bad(&"x".repeat(301)));
        assert!(MediaSpec { audio_only: Some("exe".into()), ..Default::default() }.validate().is_err());
        assert!(MediaSpec { container: Some("../x".into()), ..Default::default() }.validate().is_err());
        assert!(MediaSpec { subtitles: vec!["en;calc".into()], ..Default::default() }.validate().is_err());
        assert!(MediaSpec { format: "bv*[height<=2160][dynamic_range!=SDR]+ba/b".into(), ..Default::default() }.validate().is_ok());
    }

    fn sample() -> Value {
        json!({
            "title": "Big Buck Bunny", "uploader": "Blender", "duration": 596.0,
            "extractor_key": "Youtube", "webpage_url": "https://youtu.be/x",
            "subtitles": {"en": [], "de": [], "live_chat": []},
            "chapters": [{"title": "a"}],
            "formats": [
                {"format_id": "251", "vcodec": "none", "acodec": "opus", "filesize": 9_000_000u64},
                {"format_id": "140", "vcodec": "none", "acodec": "mp4a", "filesize": 8_000_000u64},
                {"format_id": "137", "vcodec": "avc1", "acodec": "none", "height": 1080, "fps": 30.0, "dynamic_range": "SDR", "filesize": 100_000_000u64},
                {"format_id": "303", "vcodec": "vp9", "acodec": "none", "height": 1080, "fps": 60.0, "dynamic_range": "SDR", "filesize": 120_000_000u64},
                {"format_id": "315", "vcodec": "vp9.2", "acodec": "none", "height": 2160, "fps": 60.0, "dynamic_range": "HDR10", "filesize_approx": 900_000_000u64},
                {"format_id": "18", "vcodec": "avc1", "acodec": "mp4a", "height": 360, "fps": 30.0}
            ]
        })
    }

    /// Real shape of archive.org's answer: no codec fields at all, combined video+audio files.
    #[test]
    fn sites_without_codec_fields_still_get_presets() {
        let v = json!({"title": "Big Buck Bunny", "formats": [
            {"format_id": "0", "ext": "ogv", "height": 300, "filesize": 46_935_223u64},
            {"format_id": "1", "ext": "mp4", "height": 360, "filesize": 61_878_609u64},
            {"format_id": "2", "ext": "avi", "height": 720, "filesize": 332_243_668u64}
        ]});
        let p = presets_from(&v);
        let labels: Vec<&str> = p.iter().map(|x| x.label.as_str()).collect();
        assert_eq!(labels[0], "Best quality");
        assert!(labels.contains(&"720p") && labels.contains(&"360p") && labels.contains(&"300p"), "{labels:?}");
        assert!(labels.contains(&"Audio only · MP3"));
        let p360 = p.iter().find(|x| x.label == "360p").unwrap();
        assert_eq!(p360.estimated_bytes, Some(61_878_609));
    }

    #[test]
    fn presets_list_only_what_the_site_offers() {
        let p = presets_from(&sample());
        let labels: Vec<&str> = p.iter().map(|x| x.label.as_str()).collect();
        assert_eq!(labels[0], "Best quality");
        assert!(labels.contains(&"4K60 HDR"), "{labels:?}");
        assert!(labels.contains(&"1080p60"));
        assert!(labels.contains(&"360p"));
        assert!(!labels.iter().any(|l| l.starts_with("720") || l.contains("8K")));
        assert!(labels.contains(&"Audio only · MP3"));
        let p1080 = p.iter().find(|x| x.label == "1080p60").unwrap();
        assert_eq!(p1080.estimated_bytes, Some(120_000_000 + 9_000_000));
        assert!(p1080.format.contains("height<=1080"));
        let hdr = p.iter().find(|x| x.hdr).unwrap();
        assert!(hdr.format.contains("dynamic_range!=SDR"));
        for x in &p {
            assert!(MediaSpec { format: x.format.clone(), ..Default::default() }.validate().is_ok(), "{}", x.format);
        }
    }

    #[test]
    fn info_summary_and_drm() {
        let i = info_from(&sample());
        assert_eq!(i.title, "Big Buck Bunny");
        assert_eq!(i.duration_secs, Some(596));
        assert_eq!(i.subtitles, vec!["de", "en"]);
        assert!(i.has_chapters && !i.drm && !i.is_playlist);
        let drm = info_from(&json!({"title": "x", "formats": [{"vcodec": "avc1", "acodec": "none", "has_drm": true, "height": 1080}]}));
        assert!(drm.drm);
    }

    #[test]
    fn playlist_is_detected() {
        let i = info_from(&json!({"_type": "playlist", "title": "Mix", "playlist_count": 12, "entries": [{"title": "a"}, {"title": "b"}]}));
        assert!(i.is_playlist);
        assert_eq!(i.playlist_count, Some(12));
    }

    #[test]
    fn access_checks_are_explained_not_bypassed() {
        let bot = classify_failure(&["ERROR: [youtube] x: Sign in to confirm you\u{2019}re not a bot. Use --cookies-from-browser".to_string()]);
        let msg = bot.to_string();
        assert!(msg.contains("bot check") && msg.contains("does not get around"), "{msg}");
        assert!(!msg.contains("cookies"), "no pushing users toward cookie extraction");
        assert!(classify_failure(&["ERROR: [vimeo] x: The web client only works when logged-in.".to_string()]).to_string().contains("signed in"));
        assert!(classify_failure(&["ERROR: [youtube] x: Private video. Sign in if you've been granted access".to_string()]).to_string().contains("private"));
        assert!(classify_failure(&["ERROR: x: This video is not available in your country".to_string()]).to_string().contains("region"));
    }

    #[test]
    fn output_is_forced_to_utf8() {
        let a = build_args("https://e.com/v", &MediaSpec::default(), Path::new("D:/dl"), Path::new("D:/dl/.t"), &Tools::default(), Path::new("p.txt"), 0, &[]);
        let i = a.iter().position(|x| x == "--encoding").unwrap();
        assert_eq!(a[i + 1], "utf-8");
    }

    #[test]
    fn failures_are_explained_and_drm_is_refused() {
        let drm = classify_failure(&["ERROR: [youtube] abc: This video is DRM protected".to_string()]);
        assert!(matches!(drm, EngineError::Drm));
        let other = classify_failure(&["WARNING: x".into(), "ERROR: [generic] Unsupported URL: https://e.com".into()]);
        assert!(other.to_string().contains("Unsupported URL"));
        assert_eq!(other.code(), "media");
    }
}
