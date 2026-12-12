//! Video and audio downloads through yt-dlp (with FFmpeg for merging/conversion), run as a
//! supervised child process so media tasks share the queue, pause/resume, history and progress
//! of ordinary downloads.
//!
//! Safety rules enforced here:
//! * The address is always passed after `--`, so it can never be read as an option.
//! * Every user/extension-supplied option is validated against a strict whitelist.
//! * yt-dlp's own config files are ignored (`--ignore-config`).
//! * DRM-protected media is reported and refused; nothing here tries to get around DRM or
//!   access restrictions. When a site asks for a sign-in (YouTube's "confirm you're not a bot"),
//!   the only answer offered is the user's own sign-in, and only if they turned it on
//!   ([`SignIn`]).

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

// ------------------------------------------------------------------------ sign-in

/// Browsers yt-dlp can read a sign-in from (`--cookies-from-browser`).
pub const SIGN_IN_BROWSERS: &[&str] = &["firefox", "chrome", "chromium", "edge", "brave", "opera", "vivaldi", "whale"];

/// Whether video sites see the user as signed in. Off unless the user turns it on.
///
/// Sites such as YouTube sometimes answer a connection with "sign in to confirm you're not a bot".
/// Devidm never tries to get around that check; this lets the user answer it the way the site
/// asks, with their own account. yt-dlp then sends each site only its own cookies, and the
/// cookies never appear on a command line (only the browser name or the file's path do).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SignIn {
    #[default]
    Off,
    /// Read the sign-in from this browser at the start of each request (`--cookies-from-browser`).
    Browser { browser: String },
    /// A Netscape-format cookies file the user exported (`--cookies`).
    CookiesFile { path: PathBuf },
    /// The sign-in a browser shares through the Devidm extension: the way to use Chrome, Edge,
    /// Brave or Opera, which encrypt their cookies so that other programs can't read them. The app
    /// keeps what the extension sends in its data folder (see [`shared_cookies_file`]); `file` is
    /// filled in just before use and is never saved with the settings.
    Extension {
        #[serde(skip)]
        file: PathBuf,
    },
}

impl SignIn {
    pub fn is_on(&self) -> bool {
        !matches!(self, SignIn::Off)
    }

    /// Checks the choice before it is saved and again before each use. A missing cookies file is
    /// an error, because yt-dlp would otherwise skip it silently and create an empty one.
    pub fn validate(&self) -> std::result::Result<(), String> {
        match self {
            SignIn::Off => Ok(()),
            SignIn::Browser { browser } if SIGN_IN_BROWSERS.contains(&browser.as_str()) => Ok(()),
            SignIn::Browser { browser } => Err(format!("Devidm can't read a sign-in from \"{browser}\".")),
            SignIn::CookiesFile { path } if !path.is_absolute() => {
                Err("Video sign-in: choose the cookies file with its full path.".into())
            }
            SignIn::CookiesFile { path } if !path.is_file() => Err(format!(
                "Video sign-in: the cookies file {} was not found. Choose it again in Settings › Video sign-in.",
                path.display()
            )),
            SignIn::CookiesFile { .. } => Ok(()),
            // The choice itself, as saved. Nothing may have been shared yet.
            SignIn::Extension { file } if file.as_os_str().is_empty() => Ok(()),
            SignIn::Extension { file } if !file.is_file() => Err(
                "Video sign-in: Devidm hasn't received a sign-in from the Devidm browser extension yet. In the browser you watch videos in, open the Devidm extension and turn on “Share my YouTube sign-in”."
                    .into(),
            ),
            SignIn::Extension { .. } => Ok(()),
        }
    }

    /// "Firefox", "your cookies file": for messages.
    fn source_name(&self) -> String {
        match self {
            SignIn::Off => "your browser".into(),
            SignIn::Browser { browser } => match browser.as_str() {
                "firefox" => "Firefox".into(),
                "chrome" => "Chrome".into(),
                "edge" => "Edge".into(),
                other => {
                    let mut c = other.chars();
                    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
                }
            },
            SignIn::CookiesFile { .. } => "your cookies file".into(),
            SignIn::Extension { .. } => "the Devidm extension".into(),
        }
    }

    fn push_args(&self, args: &mut Vec<String>) {
        match self {
            SignIn::Off => {}
            SignIn::Browser { browser } => {
                args.push("--cookies-from-browser".into());
                args.push(browser.clone());
            }
            SignIn::CookiesFile { path } | SignIn::Extension { file: path } => {
                args.push("--cookies".into());
                args.push(path.display().to_string());
            }
        }
    }
}

// ------------------------------------------------------------------------ shared sign-in

/// Sites whose sign-in the Devidm extension shares, and the only ones the app accepts cookies for.
pub const SHARED_SIGN_IN_SITES: &[&str] = &["youtube.com"];

/// Cookies the site sets only for a signed-in account (yt-dlp looks for the same ones).
const SIGNED_IN_COOKIES: &[&str] = &["SAPISID", "__Secure-3PAPISID", "__Secure-1PAPISID"];

const MAX_SHARED_COOKIES: usize = 300;

/// Where the app keeps the sign-in shared by the extension, under its data folder.
pub fn shared_cookies_file(data_dir: &Path) -> PathBuf {
    data_dir.join("sign-in").join("extension-cookies.txt")
}

/// One cookie as the extension reads it from the browser (`cookies.getAll`).
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct SharedCookie {
    pub domain: String,
    /// Sent only to `domain` itself, not to its subdomains.
    #[serde(default)]
    pub host_only: bool,
    #[serde(default = "root_path")]
    pub path: String,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub http_only: bool,
    /// Seconds since 1970; `None` for a cookie that ends with the browser session.
    #[serde(default)]
    pub expires: Option<f64>,
    pub name: String,
    pub value: String,
}

fn root_path() -> String {
    "/".into()
}

/// Whether these cookies belong to a signed-in account.
pub fn signed_in(cookies: &[SharedCookie]) -> bool {
    cookies.iter().any(|c| SIGNED_IN_COOKIES.contains(&c.name.as_str()) && !c.value.is_empty())
}

/// Write cookies shared by the extension as a Netscape cookies file for yt-dlp (`--cookies`).
///
/// Only [`SHARED_SIGN_IN_SITES`] are accepted: a cookie for any other site refuses the whole set.
/// Each cookie becomes one tab-separated line, so one with a tab, line break or other control
/// character in it (which could add lines of its own) is left out, as is one yt-dlp couldn't read.
pub fn netscape_cookies(cookies: &[SharedCookie]) -> std::result::Result<String, String> {
    if cookies.len() > MAX_SHARED_COOKIES {
        return Err("The browser sent more cookies than a sign-in has.".into());
    }
    let clean = |s: &str, max: usize| s.len() <= max && !s.chars().any(|c| c.is_control());
    let mut out = String::from(
        "# Netscape HTTP Cookie File\n# Your YouTube sign-in, shared by the Devidm browser extension. Whoever has this file is signed in as you.\n\n",
    );
    let mut written = 0;
    for c in cookies {
        let host = c.domain.trim_start_matches('.').to_ascii_lowercase();
        let allowed = SHARED_SIGN_IN_SITES.iter().any(|s| host == *s || host.ends_with(&format!(".{s}")));
        if !allowed || !host.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '-') || host.contains("..") {
            return Err("The browser sent cookies for a site other than YouTube, so Devidm kept none of them.".into());
        }
        let name_ok = !c.name.is_empty() && clean(&c.name, 256) && !c.name.contains(['=', ';', ' ']);
        let value_ok = clean(&c.value, 4096) && !c.value.contains(';');
        let path_ok = c.path.starts_with('/') && clean(&c.path, 1024) && !c.path.contains(' ');
        let expires = match c.expires {
            None => Some(0), // ends with the session
            Some(t) if t.is_finite() && t > 0.0 => Some(t.min(253_402_300_799.0) as u64), // the year 9999 at most
            Some(_) => None,
        };
        let (true, true, true, Some(expires)) = (name_ok, value_ok, path_ok, expires) else { continue };
        // A cookie for subdomains too is written with a leading dot and TRUE; yt-dlp checks both agree.
        let (domain, subdomains) = if c.host_only { (host, "FALSE") } else { (format!(".{host}"), "TRUE") };
        let flag = |b: bool| if b { "TRUE" } else { "FALSE" };
        let http_only = if c.http_only { "#HttpOnly_" } else { "" };
        out.push_str(&format!("{http_only}{domain}\t{subdomains}\t{}\t{}\t{expires}\t{}\t{}\n", c.path, flag(c.secure), c.name, c.value));
        written += 1;
    }
    if written == 0 {
        return Err("The browser sent no YouTube cookies. Open youtube.com and sign in there first.".into());
    }
    Ok(out)
}

// ------------------------------------------------------------------------ proxy

/// Proxy types Devidm accepts in Settings › Network.
pub const PROXY_SCHEMES: &[&str] = &["http", "https", "socks4", "socks4a", "socks5", "socks5h"];

/// What FFmpeg may open when it can't use the proxy: local files and in-memory data, no network.
const FFMPEG_NO_NETWORK: &str = "ffmpeg_i:-protocol_whitelist file,crypto,data";

/// Devidm's proxy (Settings › Network) as yt-dlp, and the FFmpeg it starts, receive it.
///
/// It goes into the child's environment (`http_proxy`, `https_proxy`, `all_proxy`), never on the
/// command line as `--proxy`: other programs on the computer can read a command line, and the
/// address may hold a user name and password. Blank leaves the environment alone, so yt-dlp
/// follows the system proxy, as the rest of Devidm does.
///
/// FFmpeg can use only an `http://` proxy. With any other kind, HLS and DASH are downloaded by
/// yt-dlp itself (`--downloader native`), and FFmpeg is not allowed onto the network at all: the
/// few streams only FFmpeg can fetch (live streams) fail instead of going around the proxy.
#[derive(Clone, Default, PartialEq)]
pub struct Proxy(Option<String>);

impl Proxy {
    /// Reads the setting. Blank means the system proxy. A value Devidm can't use is an error, not
    /// ignored: connecting without the proxy the user chose would be worse than not connecting.
    pub fn from_setting(setting: Option<&str>) -> std::result::Result<Self, String> {
        match setting.map(str::trim).filter(|s| !s.is_empty()) {
            None => Ok(Proxy(None)),
            Some(s) => normalize_proxy(s).map(|url| Proxy(Some(url))),
        }
    }

    pub fn is_set(&self) -> bool {
        self.0.is_some()
    }

    fn ffmpeg_can_use(&self) -> bool {
        self.0.as_deref().is_none_or(|url| url.starts_with("http://"))
    }

    /// Download options that keep every connection on the proxy.
    fn push_args(&self, args: &mut Vec<String>) {
        if !self.ffmpeg_can_use() {
            push(args, &["--downloader", "native", "--downloader-args", FFMPEG_NO_NETWORK]);
        }
    }

    /// Environment changes for yt-dlp: variables to set (`Some`) or remove (`None`). Both spellings
    /// are set because FFmpeg reads only `http_proxy`, and an inherited `HTTPS_PROXY` must not win.
    /// `no_proxy` is removed: Devidm's own downloads send everything through the proxy too.
    fn env(&self) -> Vec<(&'static str, Option<&str>)> {
        let Some(url) = self.0.as_deref() else { return Vec::new() };
        let mut v: Vec<(&'static str, Option<&str>)> =
            ["http_proxy", "https_proxy", "all_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"].into_iter().map(|k| (k, Some(url))).collect();
        v.extend(["no_proxy", "NO_PROXY"].into_iter().map(|k| (k, None)));
        v
    }

    /// Removes the proxy's password from a message, in case a tool ever repeats the address
    /// (`name:password@host`, as written or percent-decoded).
    fn scrub(&self, text: &str) -> String {
        let Some(pass) = self.0.as_deref().and_then(|u| url::Url::parse(u).ok()).and_then(|u| u.password().map(str::to_string)) else {
            return text.to_string();
        };
        let decoded = percent_encoding::percent_decode_str(&pass).decode_utf8_lossy().into_owned();
        text.replace(&format!(":{pass}@"), ":***@").replace(&format!(":{decoded}@"), ":***@")
    }

    fn apply(&self, c: &mut tokio::process::Command) {
        for (k, v) in self.env() {
            match v {
                Some(v) => c.env(k, v),
                None => c.env_remove(k),
            };
        }
    }
}

/// Never prints the user name or password.
impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0.as_deref().and_then(|u| url::Url::parse(u).ok()) {
            None => f.write_str("Proxy(system)"),
            Some(u) => write!(f, "Proxy({}://{}{})", u.scheme(), u.host_str().unwrap_or(""), u.port().map(|p| format!(":{p}")).unwrap_or_default()),
        }
    }
}

/// Checks a proxy address and writes it out in full, read the way Devidm's own connections read
/// it: `host:8080` means `http://host:8080`, and a SOCKS proxy without a port is on port 1080.
/// Errors never repeat the address, which may hold a password.
fn normalize_proxy(s: &str) -> std::result::Result<String, String> {
    let shape = || "The proxy must look like http://host:8080 or socks5://host:1080 (Settings › Network).".to_string();
    if s.len() > 2048 || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(shape());
    }
    let mut url = match url::Url::parse(s) {
        Ok(u) if u.has_host() => u,
        // No scheme ("host:8080", "127.0.0.1:8080"): an http proxy.
        Ok(_) | Err(url::ParseError::RelativeUrlWithoutBase) => url::Url::parse(&format!("http://{s}")).map_err(|_| shape())?,
        Err(_) => return Err(shape()),
    };
    if !PROXY_SCHEMES.contains(&url.scheme()) {
        return Err(format!(
            "Devidm can use http, https, socks4, socks4a, socks5 and socks5h proxies, not {}:// (Settings › Network).",
            url.scheme()
        ));
    }
    if url.host_str().is_none_or(str::is_empty) || !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
        return Err(shape());
    }
    if url.scheme().starts_with("socks") && url.port().is_none() {
        let _ = url.set_port(Some(1080));
    }
    Ok(url[..url::Position::AfterPort].to_string())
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
#[allow(clippy::too_many_arguments)]
pub fn build_args(
    url: &str,
    spec: &MediaSpec,
    dir: &Path,
    temp_dir: &Path,
    tools: &Tools,
    path_file: &Path,
    limit_kbps: u64,
    headers: &[(String, String)],
    sign_in: &SignIn,
    proxy: &Proxy,
) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    push(&mut a, &["--ignore-config", "--encoding", "utf-8", "--newline", "--no-colors", "--continue", "--windows-filenames", "--trim-filenames", "180"]);
    push(&mut a, &["--progress-template", "download:DVD|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s"]);
    a.push("--print-to-file".into());
    a.push("after_move:filepath".into());
    a.push(path_file.display().to_string());
    runtime_args(tools, &mut a);
    sign_in.push_args(&mut a);
    proxy.push_args(&mut a);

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

/// Turn yt-dlp's last stderr lines into a clear error. DRM is reported plainly. Access checks are
/// explained, never bypassed: the only remedy offered is the user's own sign-in.
pub fn classify_failure(stderr: &[String], sign_in: &SignIn, proxy: &Proxy) -> EngineError {
    // FFmpeg was kept off the network because it can't use this proxy (see [`Proxy`]). FFmpeg's
    // own line says so; yt-dlp's ERROR line only says that FFmpeg failed.
    if !proxy.ffmpeg_can_use() && stderr.iter().any(|l| l.contains("not on whitelist")) {
        return EngineError::Media(
            "Only FFmpeg can download this stream (live streams need it), and FFmpeg can't use a SOCKS or https:// proxy. Devidm stopped rather than connect around the proxy set in Settings › Network. An http:// proxy works for these streams.".into(),
        );
    }
    let errors: Vec<&String> = stderr.iter().filter(|l| l.contains("ERROR")).collect();
    let text = if errors.is_empty() { stderr.join(" ") } else { errors.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ") };
    let lower = text.to_ascii_lowercase();
    let from = sign_in.source_name();
    let media = |s: String| EngineError::Media(s);

    // The sign-in itself could not be read. Checked first: these messages carry file paths.
    if lower.contains("could not find") && (lower.contains("cookies database") || lower.contains("cookie database")) {
        return media(format!("Devidm couldn't find a {from} sign-in on this computer. Open {from}, sign in to the site, close {from} once, then try again (Settings › Video sign-in)."));
    }
    if lower.contains("cookie database") || lower.contains("cookies database") || lower.contains("dpapi") || lower.contains("decrypt") && lower.contains("cookie") {
        return media(format!("Devidm couldn't read the sign-in from {from}. Chrome, Edge and Brave lock and encrypt their sign-ins so other programs can't read them. Choose “Chrome, Edge, Brave or Opera”, which works through the Devidm extension, or Firefox or a cookies file (Settings › Video sign-in)."));
    }
    if lower.contains("netscape format") {
        return media("The cookies file is not a cookies.txt (Netscape format) file. Export it again and choose it in Settings › Video sign-in.".into());
    }
    // The proxy. Checked before DRM: these messages carry host names.
    if lower.contains("proxy authentication required") || lower.contains("407") && lower.contains("proxy") {
        return media(if proxy.is_set() {
            "The proxy set in Settings › Network asks for a user name and password, or didn't accept them. Put them in the address, like http://name:password@host:8080.".into()
        } else {
            "This computer's proxy asks for a user name and password. Set the proxy with them in Settings › Network, like http://name:password@host:8080.".into()
        });
    }
    // yt-dlp's own words and error names, never a bare "socks" (which could be in a page address).
    if ["unable to connect to proxy", "proxyerror", "sockshttp", "socks4error", "socks5error"].iter().any(|w| lower.contains(w)) {
        return media(if proxy.is_set() {
            "Devidm couldn't connect through the proxy set in Settings › Network. Check that the proxy is running and its address is right, or clear it to use the system proxy.".into()
        } else {
            "Devidm couldn't connect through this computer's proxy. Check the proxy in the system settings, or set one in Settings › Network.".into()
        });
    }
    if lower.contains("drm") {
        return EngineError::Drm;
    }

    if lower.contains("not a bot") || lower.contains("not a robot") {
        return media(if sign_in.is_on() {
            let fix = match sign_in {
                SignIn::CookiesFile { .. } => "Sites expire exported sign-ins: export a fresh cookies file.".to_string(),
                SignIn::Extension { .. } => "The extension shares only your YouTube sign-in. For YouTube, check that you are signed in there in your browser and that “Share my YouTube sign-in” is on; opening the extension sends Devidm a fresh copy.".to_string(),
                _ => format!("Check that you are signed in to the site in {from} (if you just signed in, close {from} once so the sign-in is saved)."),
            };
            format!("The site still asks this connection to prove it is a person (a bot check), even with the sign-in from {from}. {fix} Otherwise try again later or from another network.")
        } else {
            "The site is asking this connection to prove it is a person (a bot check). Devidm does not get around this check, but you can answer it with your own account: turn on Settings › Video sign-in. Or try again later or from another network.".into()
        });
    }
    if lower.contains("private video") {
        return media("This video is private, so it can't be downloaded.".into());
    }
    if lower.contains("confirm your age") || lower.contains("age-restricted") || lower.contains("age restricted") || lower.contains("inappropriate for some users") {
        return media(if sign_in.is_on() {
            format!("This video is age-restricted, and the account signed in through {from} could not confirm your age to the site.")
        } else {
            "This video is age-restricted: the site needs a signed-in account to confirm your age. Turn on Settings › Video sign-in to use your own.".into()
        });
    }
    if lower.contains("sign in") || lower.contains("log in") || lower.contains("logged-in") || lower.contains("login required") || lower.contains("members-only") {
        return media(if sign_in.is_on() {
            format!("This video needs an account with access (it may be members-only). The account signed in through {from} doesn't have access, or the sign-in has expired.")
        } else {
            "This video needs you to be signed in (it may be members-only). Turn on Settings › Video sign-in to use your own account.".into()
        });
    }
    if lower.contains("geo") && lower.contains("restrict") || lower.contains("not available in your country") {
        return EngineError::Media("This video is not available in your region.".into());
    }
    let cleaned = proxy.scrub(text.replace("ERROR:", "").trim());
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
/// `proxy` is the Settings › Network value (blank or `None`: the system proxy).
pub async fn inspect(tools: &Tools, url: &str, playlist: bool, sign_in: &SignIn, proxy: Option<&str>) -> Result<MediaInfo> {
    let yt = tools.yt_dlp.as_ref().ok_or(EngineError::MediaToolsMissing)?;
    sign_in.validate().map_err(EngineError::Media)?;
    let proxy = Proxy::from_setting(proxy).map_err(EngineError::Media)?;
    let mut args: Vec<String> = Vec::new();
    push(&mut args, &["--ignore-config", "--encoding", "utf-8", "--skip-download", "-J", "--no-warnings"]);
    runtime_args(tools, &mut args);
    sign_in.push_args(&mut args);
    args.push(if playlist { "--flat-playlist" } else { "--no-playlist" }.into());
    args.push("--".into());
    args.push(url.to_string());
    let mut c = command(yt);
    proxy.apply(&mut c);
    let out = tokio::time::timeout(Duration::from_secs(90), c.args(&args).output())
        .await
        .map_err(|_| EngineError::Media("the site took too long to answer".into()))??;
    if !out.status.success() {
        let err: Vec<String> = String::from_utf8_lossy(&out.stderr).lines().map(str::to_string).collect();
        return Err(classify_failure(&err, sign_in, &proxy));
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
    sign_in: &SignIn,
    proxy: Option<&str>,
    shared: Arc<JobShared>,
    cancel: CancellationToken,
) -> Result<JobOutcome> {
    spec.validate().map_err(EngineError::Media)?;
    let yt = tools.yt_dlp.as_ref().ok_or(EngineError::MediaToolsMissing)?;
    sign_in.validate().map_err(EngineError::Media)?;
    let proxy = Proxy::from_setting(proxy).map_err(EngineError::Media)?;
    tokio::fs::create_dir_all(dir).await?;
    let path_file = std::env::temp_dir().join(format!(
        "devidm-{}-{}.paths",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let args = build_args(url, spec, dir, temp_dir, tools, &path_file, limit_kbps, headers, sign_in, &proxy);

    shared.set_phase(Phase::Probing);
    if let Some(est) = spec.estimated_bytes {
        shared.total.store(est, std::sync::atomic::Ordering::Relaxed);
    }
    let mut c = command(yt);
    proxy.apply(&mut c);
    let mut child = c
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
        return Err(classify_failure(&t, sign_in, &proxy));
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
        let a = build_args("--exec=calc", &spec, Path::new("D:/dl"), Path::new("D:/dl/.t"), &Tools::default(), Path::new("p.txt"), 0, &[], &SignIn::Off, &Proxy::default());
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
        let a = build_args("https://e.com/v", &spec, Path::new("D:/dl"), Path::new("D:/dl/.t"), &tools, Path::new("p.txt"), 512, &[("Referer".into(), "https://e.com/".into()), ("Cookie".into(), "secret=1".into())], &SignIn::Off, &Proxy::default());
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
        let a = build_args("https://e.com/v", &spec, Path::new("D:/dl"), Path::new("D:/dl/.t"), &Tools::default(), Path::new("p.txt"), 0, &[], &SignIn::Off, &Proxy::default()).join(" ");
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

    fn fail(line: &str, sign_in: &SignIn) -> String {
        classify_failure(&[line.to_string()], sign_in, &Proxy::default()).to_string()
    }

    const BOT: &str = "ERROR: [youtube] x: Sign in to confirm you\u{2019}re not a bot. Use --cookies-from-browser or --cookies for the authentication.";

    #[test]
    fn access_checks_are_explained_not_bypassed() {
        let msg = fail(BOT, &SignIn::Off);
        assert!(msg.contains("bot check") && msg.contains("does not get around"), "{msg}");
        assert!(msg.contains("Settings › Video sign-in"), "the user's own sign-in is the remedy offered: {msg}");
        assert!(!msg.contains("--cookies"), "no yt-dlp flags in a message for people: {msg}");
        assert!(fail("ERROR: [vimeo] x: The web client only works when logged-in.", &SignIn::Off).contains("signed in"));
        assert!(fail("ERROR: [youtube] x: Private video. Sign in if you've been granted access", &SignIn::Off).contains("private"));
        assert!(fail("ERROR: x: This video is not available in your country", &SignIn::Off).contains("region"));
    }

    #[test]
    fn age_checks_are_not_reported_as_bot_checks() {
        let age = "ERROR: [youtube] x: Sign in to confirm your age. This video may be inappropriate for some users.";
        let msg = fail(age, &SignIn::Off);
        assert!(msg.contains("age-restricted") && !msg.contains("bot"), "{msg}");
        assert!(msg.contains("Video sign-in"), "{msg}");
        let firefox = SignIn::Browser { browser: "firefox".into() };
        assert!(fail(age, &firefox).contains("Firefox could not confirm your age"));
    }

    #[test]
    fn signed_in_failures_say_what_to_fix() {
        let firefox = SignIn::Browser { browser: "firefox".into() };
        let msg = fail(BOT, &firefox);
        assert!(msg.contains("still") && msg.contains("Firefox"), "{msg}");
        let file = SignIn::CookiesFile { path: PathBuf::from("/c.txt") };
        assert!(fail(BOT, &file).contains("export a fresh cookies file"));

        let chrome = SignIn::Browser { browser: "chrome".into() };
        let locked = fail("ERROR: Could not copy Chrome cookie database. See  https://github.com/yt-dlp/yt-dlp/issues/7271  for more info", &chrome);
        assert!(locked.contains("Chrome") && locked.contains("works through the Devidm extension"), "{locked}");
        let encrypted = fail("ERROR: Failed to decrypt with DPAPI. See  https://github.com/yt-dlp/yt-dlp/issues/10927  for more info", &chrome);
        assert!(encrypted.contains("couldn't read the sign-in from Chrome"), "{encrypted}");
        let missing = fail(r"ERROR: could not find firefox cookies database in 'C:\Users\Andrma\AppData\Roaming\Mozilla\Firefox\Profiles'", &firefox);
        assert!(missing.contains("couldn't find a Firefox sign-in"), "{missing}");
        let bad = fail("ERROR: '/c.txt' does not look like a Netscape format cookies file", &file);
        assert!(bad.contains("Netscape"), "{bad}");
    }

    #[test]
    fn sign_in_reaches_yt_dlp_only_as_a_browser_name_or_a_path() {
        let args = |si: &SignIn| build_args("https://e.com/v", &MediaSpec::default(), Path::new("D:/dl"), Path::new("D:/dl/.t"), &Tools::default(), Path::new("p.txt"), 0, &[], si, &Proxy::default());
        let off = args(&SignIn::Off);
        assert!(!off.iter().any(|a| a.starts_with("--cookies")), "off by default: {off:?}");

        let a = args(&SignIn::Browser { browser: "firefox".into() });
        let i = a.iter().position(|x| x == "--cookies-from-browser").unwrap();
        assert_eq!(a[i + 1], "firefox");
        assert!(i < a.iter().position(|x| x == "--").unwrap(), "options come before the address");

        let a = args(&SignIn::CookiesFile { path: PathBuf::from("/home/u/yt.txt") });
        let i = a.iter().position(|x| x == "--cookies").unwrap();
        assert_eq!(a[i + 1], "/home/u/yt.txt");
    }

    #[test]
    fn sign_in_choices_are_validated() {
        assert!(SignIn::Off.validate().is_ok());
        assert!(SignIn::Browser { browser: "firefox".into() }.validate().is_ok());
        assert!(SignIn::Browser { browser: "firefox --exec calc".into() }.validate().is_err());
        assert!(SignIn::Browser { browser: "".into() }.validate().is_err());
        assert!(SignIn::CookiesFile { path: PathBuf::from("cookies.txt") }.validate().is_err(), "relative paths are refused");
        let dir = std::env::temp_dir().join(format!("devidm-signin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cookies.txt");
        let missing = SignIn::CookiesFile { path: file.clone() };
        assert!(missing.validate().unwrap_err().contains("not found"), "yt-dlp would silently create a missing file");
        std::fs::write(&file, "# Netscape HTTP Cookie File\n").unwrap();
        assert!(missing.validate().is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sign_in_setting_round_trips_and_defaults_to_off() {
        let v = serde_json::to_value(SignIn::Browser { browser: "firefox".into() }).unwrap();
        assert_eq!(v, json!({"kind": "browser", "browser": "firefox"}));
        let f: SignIn = serde_json::from_value(json!({"kind": "cookies_file", "path": "C:/x/c.txt"})).unwrap();
        assert_eq!(f, SignIn::CookiesFile { path: PathBuf::from("C:/x/c.txt") });
        assert_eq!(SignIn::default(), SignIn::Off);
    }

    fn shared(domain: &str, name: &str, value: &str) -> SharedCookie {
        SharedCookie { domain: domain.into(), host_only: false, path: "/".into(), secure: true, http_only: false, expires: Some(1_900_000_000.5), name: name.into(), value: value.into() }
    }

    #[test]
    fn shared_cookies_are_written_as_a_netscape_file() {
        let host_only = SharedCookie { host_only: true, http_only: true, secure: false, expires: None, ..shared("www.youtube.com", "YSC", "a b") };
        let text = netscape_cookies(&[shared(".youtube.com", "SAPISID", "x/y"), host_only, shared("m.youtube.com", "PREF", "f6=4&tz=Asia.Dubai")]).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "# Netscape HTTP Cookie File", "yt-dlp reads only files that start like this");
        assert_eq!(lines[3], ".youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tx/y");
        assert_eq!(lines[4], "#HttpOnly_www.youtube.com\tFALSE\t/\tFALSE\t0\tYSC\ta b", "host-only, session cookie");
        assert_eq!(lines[5], ".m.youtube.com\tTRUE\t/\tTRUE\t1900000000\tPREF\tf6=4&tz=Asia.Dubai");
        assert_eq!(lines.len(), 6);
    }

    #[test]
    fn shared_cookies_cannot_add_lines_or_other_sites() {
        // One bad field never becomes a line of its own; the cookie is left out.
        for bad in [
            SharedCookie { value: "1\n.evil.com\tTRUE\t/\tFALSE\t0\tSID\t2".into(), ..shared(".youtube.com", "A", "") },
            SharedCookie { value: "1\t2".into(), ..shared(".youtube.com", "A", "") },
            shared(".youtube.com", "A\tB", "1"),
            shared(".youtube.com", "A=B", "1"),
            shared(".youtube.com", "", "1"),
            SharedCookie { path: "/\n".into(), ..shared(".youtube.com", "A", "1") },
            SharedCookie { path: "watch".into(), ..shared(".youtube.com", "A", "1") },
            SharedCookie { expires: Some(f64::NAN), ..shared(".youtube.com", "A", "1") },
            SharedCookie { expires: Some(-5.0), ..shared(".youtube.com", "A", "1") },
        ] {
            let text = netscape_cookies(&[bad.clone(), shared(".youtube.com", "SAPISID", "ok")]).unwrap();
            assert_eq!(text.lines().filter(|l| !l.is_empty() && !l.starts_with("# ")).count(), 1, "{bad:?}\n{text}");
            assert!(netscape_cookies(&[bad]).is_err());
        }
        // Another site, even one that merely ends in the same letters, refuses the whole set.
        for domain in [".google.com", "notyoutube.com", ".youtube.com.evil.net", "youtube.com\t", "you\ntube.com", ".youtube..com", ""] {
            let e = netscape_cookies(&[shared(".youtube.com", "SAPISID", "ok"), shared(domain, "SID", "1")]).unwrap_err();
            assert!(e.contains("other than YouTube"), "{domain:?}: {e}");
        }
        assert!(netscape_cookies(&[]).unwrap_err().contains("sign in"));
        let many: Vec<SharedCookie> = (0..=MAX_SHARED_COOKIES).map(|i| shared(".youtube.com", &format!("c{i}"), "1")).collect();
        assert!(netscape_cookies(&many).is_err());
        let far = SharedCookie { expires: Some(1e300), ..shared(".youtube.com", "A", "1") };
        assert!(netscape_cookies(&[far]).unwrap().contains("\t253402300799\t"));
    }

    #[test]
    fn a_signed_in_account_is_recognised() {
        assert!(signed_in(&[shared(".youtube.com", "PREF", "1"), shared(".youtube.com", "SAPISID", "abc")]));
        assert!(signed_in(&[shared(".youtube.com", "__Secure-3PAPISID", "abc")]));
        assert!(!signed_in(&[shared(".youtube.com", "PREF", "1"), shared(".youtube.com", "VISITOR_INFO1_LIVE", "x")]));
        assert!(!signed_in(&[shared(".youtube.com", "SAPISID", "")]));
    }

    #[test]
    fn the_extension_sign_in_is_used_as_a_cookies_file() {
        let saved: SignIn = serde_json::from_value(json!({"kind": "extension"})).unwrap();
        assert_eq!(saved, SignIn::Extension { file: PathBuf::new() });
        let with_path: SignIn = serde_json::from_value(json!({"kind": "extension", "file": "C:/x.txt"})).unwrap();
        assert_eq!(with_path, saved, "a path is never read from the settings");
        assert_eq!(serde_json::to_value(SignIn::Extension { file: "/data/x".into() }).unwrap(), json!({"kind": "extension"}));
        assert!(saved.validate().is_ok(), "the choice can be saved before anything is shared");

        let dir = std::env::temp_dir().join(format!("devidm-ext-signin-{}", std::process::id()));
        let file = shared_cookies_file(&dir);
        assert!(file.starts_with(&dir));
        let used = SignIn::Extension { file: file.clone() };
        assert!(used.validate().unwrap_err().contains("Share my YouTube sign-in"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "# Netscape HTTP Cookie File\n").unwrap();
        assert!(used.validate().is_ok());
        let _ = std::fs::remove_dir_all(&dir);

        let a = build_args("https://e.com/v", &MediaSpec::default(), Path::new("D:/dl"), Path::new("D:/dl/.t"), &Tools::default(), Path::new("p.txt"), 0, &[], &used, &Proxy::default());
        let i = a.iter().position(|x| x == "--cookies").unwrap();
        assert_eq!(a[i + 1], file.display().to_string());
        assert!(i < a.iter().position(|x| x == "--").unwrap());

        let msg = fail(BOT, &used);
        assert!(msg.contains("the Devidm extension") && msg.contains("opening the extension sends Devidm a fresh copy"), "{msg}");
    }

    fn proxy(s: &str) -> Proxy {
        Proxy::from_setting(Some(s)).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn proxy_setting_is_checked_and_written_out_in_full() {
        for blank in [None, Some(""), Some("   ")] {
            assert!(!Proxy::from_setting(blank).unwrap().is_set(), "blank is the system proxy: {blank:?}");
        }
        for (given, full) in [
            ("http://host:8080", "http://host:8080"),
            ("HTTP://Proxy.Example:8080/", "http://proxy.example:8080"),
            ("host:8080", "http://host:8080"),
            ("127.0.0.1:3128", "http://127.0.0.1:3128"),
            ("[::1]:8080", "http://[::1]:8080"),
            ("name:pa%40ss@host:8080", "http://name:pa%40ss@host:8080"),
            ("https://proxy.example:8443", "https://proxy.example:8443"),
            ("  socks5://10.0.0.1  ", "socks5://10.0.0.1:1080"),
            ("socks5h://name:secret@host:9050", "socks5h://name:secret@host:9050"),
            ("socks4a://host", "socks4a://host:1080"),
        ] {
            assert_eq!(proxy(given).0.as_deref(), Some(full), "{given}");
        }
        for bad in [
            "ftp://host:21",
            "http://host:8080 --exec calc",
            "http://host:8080\n--exec=calc",
            "http://host:8080/some/path",
            "http://host:8080/?x=1",
            "http://host:8080/#x",
            "http://",
            "socks5://",
            "file:///etc/passwd",
            "http://name:hunter2@host:8080/oops",
        ] {
            let e = Proxy::from_setting(Some(bad)).expect_err(bad);
            assert!(e.contains("Settings › Network") && !e.contains("hunter2"), "{bad}: {e}");
        }
        assert!(Proxy::from_setting(Some("ftp://host:21")).unwrap_err().contains("not ftp://"));
    }

    #[test]
    fn proxy_reaches_yt_dlp_only_through_its_environment() {
        let p = proxy("http://name:s3cret@127.0.0.1:3128");
        let a = build_args("https://e.com/v", &MediaSpec::default(), Path::new("D:/dl"), Path::new("D:/dl/.t"), &Tools::default(), Path::new("p.txt"), 0, &[], &SignIn::Off, &p);
        assert!(!a.iter().any(|x| x.contains("s3cret") || x.contains("3128") || x.starts_with("--proxy")), "never on the command line: {a:?}");
        assert_eq!(a[a.len() - 2], "--", "the address stays last");

        let envs = |p: &Proxy| {
            let mut c = tokio::process::Command::new("yt-dlp");
            p.apply(&mut c);
            c.as_std().get_envs().map(|(k, v)| (k.to_string_lossy().to_lowercase(), v.map(|v| v.to_string_lossy().into_owned()))).collect::<Vec<_>>()
        };
        let set = envs(&p);
        for k in ["http_proxy", "https_proxy", "all_proxy"] {
            assert!(set.contains(&(k.into(), Some("http://name:s3cret@127.0.0.1:3128".into()))), "{k}: {set:?}");
        }
        assert!(set.contains(&("no_proxy".into(), None)), "no exceptions, as in Devidm's own downloads: {set:?}");
        assert!(envs(&Proxy::default()).is_empty(), "blank leaves the environment alone (system proxy)");
        let shown = format!("{p:?}");
        assert!(!shown.contains("s3cret") && !shown.contains("name") && shown.contains("127.0.0.1:3128"), "{shown}");
    }

    #[test]
    fn ffmpeg_stays_off_the_network_when_it_cant_use_the_proxy() {
        let args = |p: &Proxy| build_args("https://e.com/v", &MediaSpec::default(), Path::new("D:/dl"), Path::new("D:/dl/.t"), &Tools::default(), Path::new("p.txt"), 0, &[], &SignIn::Off, p);
        for p in [Proxy::default(), proxy("http://host:8080")] {
            assert!(!args(&p).iter().any(|a| a.starts_with("--downloader")), "FFmpeg can use {p:?}");
        }
        for p in [proxy("socks5://host:1080"), proxy("socks4://host"), proxy("https://host:8443")] {
            let a = args(&p);
            let i = a.iter().position(|x| x == "--downloader").unwrap_or_else(|| panic!("{p:?}: {a:?}"));
            assert_eq!(a[i + 1], "native", "HLS and DASH stay in yt-dlp, on the proxy");
            let j = a.iter().position(|x| x == "--downloader-args").unwrap();
            assert_eq!(a[j + 1], "ffmpeg_i:-protocol_whitelist file,crypto,data");
            assert!(j < a.iter().position(|x| x == "--").unwrap());
        }
    }

    #[test]
    fn proxy_failures_are_explained_without_the_password() {
        let socks = proxy("socks5://name:s3cret@host:1080");
        let http = proxy("http://name:pa%40ss@host:8080");
        let fail = |lines: &[&str], p: &Proxy| classify_failure(&lines.iter().map(|l| l.to_string()).collect::<Vec<_>>(), &SignIn::Off, p).to_string();

        let blocked = ["[https @ 0x5581] Protocol 'https' not on whitelist 'file,crypto,data'!", "ERROR: ffmpeg exited with code 1"];
        assert!(fail(&blocked, &socks).contains("FFmpeg can't use a SOCKS or https:// proxy"));
        assert!(!fail(&blocked, &http).contains("FFmpeg can't use"), "an http proxy is not the reason");

        let refused = "ERROR: [generic] x: Unable to download webpage: ('Unable to connect to proxy', NewConnectionError(\"HTTPConnection(host='127.0.0.1', port=9): Failed to establish a new connection: [Errno 111] Connection refused\")) (caused by ProxyError('...'))";
        assert!(fail(&[refused], &http).contains("couldn't connect through the proxy set in Settings › Network"));
        assert!(fail(&[refused], &Proxy::default()).contains("this computer's proxy"));
        let socks_down = "ERROR: [generic] x: Unable to download webpage: SocksHTTPConnection(host='127.0.0.1', port=8): Failed to establish a new connection: [Errno 111] Connection refused (caused by TransportError(\"...\"))";
        assert!(fail(&[socks_down], &socks).contains("couldn't connect through the proxy"));
        let auth = "ERROR: [generic] x: Unable to download webpage: ('Unable to connect to proxy', OSError('Tunnel connection failed: 407 Proxy Authentication Required')) (caused by ProxyError(...))";
        assert!(fail(&[auth], &http).contains("asks for a user name and password"));

        let not_proxy = fail(&["ERROR: [generic] Unable to download webpage: HTTP Error 404: Not Found https://shop.example/wool-socks-error"], &socks);
        assert!(!not_proxy.contains("proxy"), "a page about socks is not a proxy failure: {not_proxy}");

        let leaked = fail(&["ERROR: something went wrong with http://name:s3cret@host:1080"], &socks);
        assert!(!leaked.contains("s3cret") && leaked.contains("http://name:***@host:1080"), "{leaked}");
        assert!(!fail(&["ERROR: odd: name:pa@ss@host"], &http).contains("pa@ss"), "decoded password removed too");
        let short = proxy("http://name:a@host:8080");
        assert!(fail(&["ERROR: a bad answer"], &short).contains("a bad answer"), "other words are left alone");
    }

    #[test]
    fn output_is_forced_to_utf8() {
        let a = build_args("https://e.com/v", &MediaSpec::default(), Path::new("D:/dl"), Path::new("D:/dl/.t"), &Tools::default(), Path::new("p.txt"), 0, &[], &SignIn::Off, &Proxy::default());
        let i = a.iter().position(|x| x == "--encoding").unwrap();
        assert_eq!(a[i + 1], "utf-8");
    }

    #[test]
    fn failures_are_explained_and_drm_is_refused() {
        let drm = classify_failure(&["ERROR: [youtube] abc: This video is DRM protected".to_string()], &SignIn::Off, &Proxy::default());
        assert!(matches!(drm, EngineError::Drm));
        let other = classify_failure(&["WARNING: x".into(), "ERROR: [generic] Unsupported URL: https://e.com".into()], &SignIn::Off, &Proxy::default());
        assert!(other.to_string().contains("Unsupported URL"));
        assert_eq!(other.code(), "media");
    }
}
