//! Real media tests: they install yt-dlp + FFmpeg (checksum-verified) and run real downloads.
//!
//! * `real_site_download`: a real site (archive.org's CC-BY 3.0 "Big Buck Bunny"): inspect and
//!   download through the manager.
//! * `hls_merge_pause_resume`: separate video and audio HLS streams generated with real FFmpeg
//!   and served by a throttled local server. Real yt-dlp, FFmpeg and HTTP, but synthetic content
//!   (a test pattern), not a real site. Covers merging, MP3 conversion, pause and resume.
//!
//! * `deno_release_is_verified_and_installed`: the real latest Deno release for Windows, checked
//!   against the checksum Deno publishes, unpacked to `deno.exe`, and skipped when already current.
//! * `sign_in_reaches_only_its_own_site`: the video sign-in (a cookies file) reaches the site it
//!   belongs to, never another site, and never for requests queued by an AI assistant (MCP).
//!   Real yt-dlp against a local server. Outside Windows it uses yt-dlp from PATH.
//!
//! They need internet and download ~200 MB of tools the first time, so they are ignored by default:
//!   DEVIDM_MEDIA_TEST_DIR=E:\scratch cargo test -p devidm-engine --test media_real -- --ignored --nocapture --test-threads=1
//! Tools are cached in that folder, so later runs are quick.

use devidm_engine::manager::ASSISTANT_SOURCE;
use devidm_engine::media::{MediaSpec, SignIn, Tools};
use devidm_engine::{mediatools, AddRequest, Manager, TaskStatus, TaskView};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn data_dir() -> PathBuf {
    std::env::var_os("DEVIDM_MEDIA_TEST_DIR")
        .map(PathBuf::from)
        .expect("set DEVIDM_MEDIA_TEST_DIR to an empty scratch folder (not your real Devidm data)")
}

async fn setup() -> (Manager, Tools, PathBuf) {
    let data = data_dir();
    std::fs::create_dir_all(&data).unwrap();
    let out = data.join("downloads");
    std::fs::create_dir_all(&out).unwrap();
    let client = devidm_engine::build_client(&Default::default()).unwrap();
    let last = Arc::new(std::sync::Mutex::new(String::new()));
    let l2 = last.clone();
    let report = mediatools::install(
        &client,
        &data,
        Arc::new(move |step, _done, total| {
            let mut l = l2.lock().unwrap();
            if *l != step {
                println!("[tools] {step} {}", total.map(|t| format!("({} MB)", t / 1_000_000)).unwrap_or_default());
                *l = step.to_string();
            }
        }),
    )
    .await
    .expect("tool install");
    println!("[tools] yt-dlp updated: {}, ffmpeg updated: {}", report.yt_dlp_updated, report.ffmpeg_updated);
    let m = Manager::open(&data).unwrap();
    let tools = m.media_tools();
    assert!(tools.yt_dlp.as_ref().unwrap().starts_with(&data), "uses the managed copy");
    assert!(tools.ffmpeg.is_some() && tools.ffprobe.is_some());
    (m, tools, out)
}

async fn wait_for(m: &Manager, id: u64, what: &str, limit: Duration, ok: impl Fn(&TaskView) -> bool) -> TaskView {
    let start = Instant::now();
    loop {
        let t = m.list().into_iter().find(|t| t.id == id).expect("task exists");
        if ok(&t) {
            return t;
        }
        if t.status == TaskStatus::Failed {
            panic!("task failed while waiting for {what}: {:?} ({:?})", t.error, t.error_code);
        }
        assert!(start.elapsed() < limit, "timed out waiting for {what}; status {:?}, {} bytes", t.status, t.downloaded);
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn probe(tools: &Tools, file: &Path, entries: &str) -> String {
    let out = std::process::Command::new(tools.ffprobe.as_ref().unwrap())
        .args(["-v", "error", "-show_entries", entries, "-of", "csv=p=0"])
        .arg(file)
        .output()
        .expect("run ffprobe");
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs internet; downloads tools and a video"]
async fn real_site_download() {
    let (m, tools, out) = setup().await;
    let url = "https://archive.org/details/BigBuckBunny_124";

    let info = m.media_inspect(url, false, None).await.expect("inspect");
    println!("[inspect] {:?}, {:?}s, {} presets", info.title, info.duration_secs, info.presets.len());
    for p in &info.presets {
        println!("          - {:<14} est {:?}", p.label, p.estimated_bytes);
    }
    assert!(info.title.contains("Big Buck Bunny") && !info.drm && !info.is_playlist);
    let p = info.presets.iter().find(|p| p.label == "360p").expect("a 360p preset");

    let id = m
        .add(AddRequest {
            url: url.into(),
            dir: Some(out.clone()),
            media: Some(MediaSpec { format: p.format.clone(), embed_metadata: true, estimated_bytes: p.estimated_bytes, ..Default::default() }),
            ..Default::default()
        })
        .unwrap();
    let t = wait_for(&m, id, "download", Duration::from_secs(600), |t| t.status == TaskStatus::Completed).await;
    let file = t.path.clone().unwrap();
    let len = std::fs::metadata(&file).unwrap().len();
    println!("[site] {} ({len} bytes)", file.display());
    assert!(len > 40_000_000, "a full-length 360p movie, got {len}");
    let streams = probe(&tools, &file, "stream=codec_type");
    assert!(streams.contains("video") && streams.contains("audio"), "{streams:?}");
    let dur: f64 = probe(&tools, &file, "format=duration").trim().parse().unwrap();
    assert!((dur - 596.0).abs() < 5.0, "duration {dur}");
    assert_eq!(t.category, "Video");
    m.shutdown().await;
}

/// Minimal static HTTP server that delays each media segment, so downloads take long enough to
/// pause. Only plain file names are served (no path separators).
fn serve(dir: PathBuf, segment_delay: Duration) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let dir = dir.clone();
            std::thread::spawn(move || {
                let mut s = s;
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let name = req.split_whitespace().nth(1).unwrap_or("/").trim_start_matches('/').to_string();
                let ok = !name.is_empty() && !name.contains(['/', '\\']) && !name.contains("..");
                match ok.then(|| std::fs::read(dir.join(&name)).ok()).flatten() {
                    Some(body) => {
                        if name.ends_with(".ts") {
                            std::thread::sleep(segment_delay);
                        }
                        let ctype = if name.ends_with(".m3u8") { "application/vnd.apple.mpegurl" } else { "video/mp2t" };
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        let _ = s.write_all(head.as_bytes());
                        let _ = s.write_all(&body);
                    }
                    None => {
                        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
            });
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs internet to install tools the first time"]
async fn hls_merge_pause_resume() {
    let (m, tools, _shared_out) = setup().await;
    // Fresh folder every run: yt-dlp skips files that already exist, which would hide pause/resume.
    let out = data_dir().join("downloads-hls");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();

    // A 40 s test pattern + tone, packaged as HLS with the video and audio as SEPARATE streams.
    let hls = data_dir().join("hls");
    let _ = std::fs::remove_dir_all(&hls);
    std::fs::create_dir_all(&hls).unwrap();
    let st = std::process::Command::new(tools.ffmpeg.as_ref().unwrap())
        .current_dir(&hls)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100", "-t", "40"])
        .args(["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", "50", "-c:a", "aac", "-b:a", "64k", "-map", "0:v", "-map", "1:a"])
        .args(["-f", "hls", "-hls_time", "2", "-hls_playlist_type", "vod", "-master_pl_name", "master.m3u8"])
        .args(["-var_stream_map", "v:0,agroup:aud,name:video a:0,agroup:aud,name:audio,default:yes", "-hls_segment_filename", "%v_%03d.ts", "%v.m3u8"])
        .status()
        .expect("run ffmpeg");
    assert!(st.success(), "ffmpeg could not build the test stream");
    let port = serve(hls.clone(), Duration::from_millis(450));
    let url = format!("http://127.0.0.1:{port}/master.m3u8");

    let info = m.media_inspect(&url, false, None).await.expect("inspect hls");
    println!("[inspect] presets: {:?}", info.presets.iter().map(|p| p.label.as_str()).collect::<Vec<_>>());
    assert!(info.presets.iter().any(|p| p.label == "360p"));

    // 1. Separate streams merged into one MP4.
    let id = m
        .add(AddRequest { url: url.clone(), dir: Some(out.clone()), media: Some(MediaSpec { container: Some("mp4".into()), ..Default::default() }), ..Default::default() })
        .unwrap();
    wait_for(&m, id, "download to start", Duration::from_secs(60), |t| t.status == TaskStatus::Downloading && t.downloaded > 0).await;
    m.pause(id);
    let paused = wait_for(&m, id, "pause", Duration::from_secs(30), |t| t.status == TaskStatus::Paused).await;
    println!("[pause] paused after {} bytes", paused.downloaded);
    assert!(out.join(format!(".devidm-media-{id}")).exists(), "partial data is kept so resume can continue");
    m.resume(id);
    let t = wait_for(&m, id, "completion after resume", Duration::from_secs(180), |t| t.status == TaskStatus::Completed).await;
    let file = t.path.clone().unwrap();
    println!("[merge] {} ({} bytes)", file.display(), std::fs::metadata(&file).unwrap().len());
    assert_eq!(file.extension().and_then(|e| e.to_str()), Some("mp4"));
    let streams = probe(&tools, &file, "stream=codec_type");
    assert!(streams.contains("video") && streams.contains("audio"), "merged file has both, got {streams:?}");
    let dur: f64 = probe(&tools, &file, "format=duration").trim().parse().unwrap();
    assert!((dur - 40.0).abs() < 2.0, "duration {dur}");
    assert!(!out.join(format!(".devidm-media-{id}")).exists(), "no partial files left behind");

    // 2. Audio extraction to MP3.
    let aid = m
        .add(AddRequest { url: url.clone(), dir: Some(out.clone()), media: Some(MediaSpec { audio_only: Some("mp3".into()), ..Default::default() }), ..Default::default() })
        .unwrap();
    let t = wait_for(&m, aid, "mp3", Duration::from_secs(180), |t| t.status == TaskStatus::Completed).await;
    let mp3 = t.path.clone().unwrap();
    assert_eq!(mp3.extension().and_then(|e| e.to_str()), Some("mp3"));
    let streams = probe(&tools, &mp3, "stream=codec_type");
    assert!(streams.contains("audio") && !streams.contains("video"), "{streams:?}");
    assert_eq!(t.category, "Music");

    // 3. Removing an unfinished media task removes its partial files.
    let rid = m
        .add(AddRequest { url, dir: Some(out.clone()), media: Some(MediaSpec::default()), ..Default::default() })
        .unwrap();
    wait_for(&m, rid, "start", Duration::from_secs(60), |t| t.status == TaskStatus::Downloading && t.downloaded > 0).await;
    let temp = out.join(format!(".devidm-media-{rid}"));
    assert!(temp.exists());
    m.remove(rid, false);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!temp.exists(), "removing the task cleans its partial files");

    m.shutdown().await;
}

/// Serves any `/<name>.mp4` as a small video file and records the `Cookie` header of every
/// request ("" when there was none).
fn serve_recording_cookies() -> (u16, Arc<std::sync::Mutex<Vec<String>>>) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let rec = seen.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let rec = rec.clone();
            std::thread::spawn(move || {
                let mut s = s;
                let mut buf = [0u8; 8192];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let cookie = req.lines().find_map(|l| l.strip_prefix("Cookie: ").or_else(|| l.strip_prefix("cookie: "))).unwrap_or("").to_string();
                rec.lock().unwrap().push(cookie);
                let body = vec![0u8; 64 * 1024];
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = s.write_all(head.as_bytes());
                if !req.starts_with("HEAD ") {
                    let _ = s.write_all(&body);
                }
            });
        }
    });
    (port, seen)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs yt-dlp (installed from the internet on Windows, from PATH elsewhere)"]
async fn sign_in_reaches_only_its_own_site() {
    let (m, out) = if cfg!(windows) {
        let (m, _, out) = setup().await;
        (m, out)
    } else {
        let data = data_dir();
        let out = data.join("downloads");
        std::fs::create_dir_all(&out).unwrap();
        let m = Manager::open(&data).unwrap();
        assert!(m.media_tools().ready(), "put yt-dlp on PATH");
        (m, out)
    };
    let out = out.join("sign-in");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let (port, seen) = serve_recording_cookies();
    let url = |name: &str| format!("http://127.0.0.1:{port}/{name}.mp4");

    // A cookies file holding a sign-in for this site and one for a different site.
    let cookies = data_dir().join("sign-in-cookies.txt");
    std::fs::write(
        &cookies,
        "# Netscape HTTP Cookie File\n127.0.0.1\tFALSE\t/\tFALSE\t4102444800\tSID\tsigned-in-as-you\n.example.com\tTRUE\t/\tFALSE\t4102444800\tOTHER\tnot-for-this-site\n",
    )
    .unwrap();
    let mut s = m.settings();
    s.media_sign_in = SignIn::CookiesFile { path: cookies.clone() };
    m.set_settings(s.clone()).unwrap();

    let download = |name: &str, source: &str| {
        m.add(AddRequest { url: url(name), dir: Some(out.clone()), media: Some(MediaSpec::default()), source: Some(source.into()), ..Default::default() })
            .unwrap()
    };
    let take = || std::mem::take(&mut *seen.lock().unwrap());

    // 1. The user's own download is signed in, with this site's cookie only.
    let id = download("mine", "manual");
    wait_for(&m, id, "signed-in download", Duration::from_secs(120), |t| t.status == TaskStatus::Completed).await;
    let got = take();
    println!("[sign-in] user download sent: {got:?}");
    assert!(!got.is_empty() && got.iter().all(|c| c.contains("SID=signed-in-as-you")), "{got:?}");
    assert!(got.iter().all(|c| !c.contains("OTHER")), "another site's cookie leaked: {got:?}");

    // 2. The same kind of download queued by an assistant is never signed in.
    let id = download("assistant", ASSISTANT_SOURCE);
    wait_for(&m, id, "assistant download", Duration::from_secs(120), |t| t.status == TaskStatus::Completed).await;
    let got = take();
    println!("[sign-in] assistant download sent: {got:?}");
    assert!(!got.is_empty() && got.iter().all(|c| c.is_empty()), "{got:?}");

    // 3. Inspection follows the same rule.
    m.media_inspect(&url("look"), false, Some("manual")).await.expect("inspect");
    assert!(take().iter().all(|c| c.contains("SID=signed-in-as-you")));
    m.media_inspect(&url("look"), false, Some(ASSISTANT_SOURCE)).await.expect("inspect as assistant");
    assert!(take().iter().all(|c| c.is_empty()));

    // 4. A cookies file that disappeared is reported, and yt-dlp never runs (it would quietly
    //    create an empty file in its place).
    std::fs::remove_file(&cookies).unwrap();
    let id = download("gone", "manual");
    let t = wait_for(&m, id, "failure", Duration::from_secs(30), |t| t.status == TaskStatus::Failed).await;
    println!("[sign-in] missing file: {:?}", t.error);
    assert!(t.error.as_deref().unwrap_or("").contains("was not found"), "{:?}", t.error);
    assert!(take().is_empty(), "nothing was requested");
    assert!(!cookies.exists(), "the missing file was not re-created");

    s.media_sign_in = SignIn::Off;
    m.set_settings(s).unwrap();
    m.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs internet; downloads Deno (about 45 MB)"]
async fn deno_release_is_verified_and_installed() {
    // A data folder of its own, so `Tools::locate` can be pointed at exactly this install.
    let data = data_dir().join("deno-data");
    let dir = devidm_engine::media::tools_dir(&data);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let client = devidm_engine::build_client(&Default::default()).unwrap();
    let steps = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s2 = steps.clone();
    let progress: mediatools::ProgressFn = Arc::new(move |step, _, _| {
        let mut s = s2.lock().unwrap();
        if s.last().map(String::as_str) != Some(step) {
            s.push(step.to_string());
        }
    });

    assert!(mediatools::install_deno(&client, &dir, &progress).await.expect("install Deno"), "first run downloads");
    let exe = std::fs::read(dir.join("deno.exe")).unwrap();
    println!("[deno] deno.exe {} bytes; steps {:?}", exe.len(), steps.lock().unwrap());
    assert!(exe.starts_with(b"MZ") && exe.len() > 50_000_000, "a Windows program of the expected size");
    let stamp = std::fs::read_to_string(dir.join("deno.sha256")).unwrap();
    assert!(stamp.len() == 64 && stamp.chars().all(|c| c.is_ascii_hexdigit()), "{stamp:?}");
    let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    assert!(!left.iter().any(|n| n.contains("download") || n.ends_with(".part")), "no leftovers: {left:?}");

    steps.lock().unwrap().clear();
    assert!(!mediatools::install_deno(&client, &dir, &progress).await.unwrap(), "already current: nothing downloaded");
    assert_eq!(*steps.lock().unwrap(), vec!["Checking Deno".to_string()]);
    if cfg!(windows) {
        // Devidm's own copy is the one handed to yt-dlp (`--js-runtimes deno:<path>`).
        assert_eq!(Tools::locate(&data).js_runtime, Some(("deno".to_string(), dir.join("deno.exe"))));
    }
}
