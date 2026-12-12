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
//! * `extension_sign_in_is_read_by_yt_dlp`: the sign-in the browser extension shares is written
//!   as a cookies file yt-dlp reads in full, and goes to no other site. yt-dlp as above.
//! * `proxy_carries_every_video_connection`: Settings › Network's proxy (HTTP and SOCKS5, each
//!   with a password) carries every lookup and download connection, FFmpeg's included; a live
//!   stream FFmpeg can't fetch through SOCKS fails instead of connecting directly; the password
//!   is on no command line. Real yt-dlp and FFmpeg (from PATH outside Windows), local proxies.
//!
//! They need internet and download ~200 MB of tools the first time, so they are ignored by default:
//!   DEVIDM_MEDIA_TEST_DIR=E:\scratch cargo test -p devidm-engine --test media_real -- --ignored --nocapture --test-threads=1
//! Tools are cached in that folder, so later runs are quick.

use devidm_engine::manager::ASSISTANT_SOURCE;
use devidm_engine::media::{MediaSpec, SharedCookie, SignIn, Tools};
use devidm_engine::{mediatools, AddRequest, Manager, TaskStatus, TaskView};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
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

/// On Windows the managed tools (installed from the internet); elsewhere yt-dlp and FFmpeg from PATH.
async fn setup_or_path() -> (Manager, Tools, PathBuf) {
    if cfg!(windows) {
        return setup().await;
    }
    let data = data_dir();
    let out = data.join("downloads");
    std::fs::create_dir_all(&out).unwrap();
    let m = Manager::open(&data).unwrap();
    let tools = m.media_tools();
    assert!(tools.ready() && tools.ffmpeg.is_some(), "put yt-dlp and FFmpeg on PATH");
    (m, tools, out)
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
    let (m, _, out) = setup_or_path().await;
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

/// A YouTube cookie as the extension sends it.
fn yt_cookie(name: &str, value: &str) -> SharedCookie {
    SharedCookie { domain: ".youtube.com".into(), host_only: false, path: "/".into(), secure: true, http_only: false, expires: Some(1_900_000_000.0), name: name.into(), value: value.into() }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs yt-dlp (installed from the internet on Windows, from PATH elsewhere)"]
async fn extension_sign_in_is_read_by_yt_dlp() {
    let (m, _, out) = setup_or_path().await;
    let out = out.join("extension-sign-in");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let (port, seen) = serve_recording_cookies();
    let url = |name: &str| format!("http://127.0.0.1:{port}/{name}.mp4");
    let download = |name: &str| {
        m.add(AddRequest { url: url(name), dir: Some(out.clone()), media: Some(MediaSpec::default()), source: Some("manual".into()), ..Default::default() }).unwrap()
    };
    let take = || std::mem::take(&mut *seen.lock().unwrap());

    let mut s = m.settings();
    s.media_sign_in = SignIn::Extension { file: PathBuf::new() };
    m.set_settings(s.clone()).unwrap();
    m.forget_shared_sign_in();

    // 1. Chosen, but nothing shared yet: explained, and yt-dlp never runs.
    let id = download("early");
    let t = wait_for(&m, id, "failure", Duration::from_secs(30), |t| t.status == TaskStatus::Failed).await;
    println!("[extension] nothing shared: {:?}", t.error);
    assert!(t.error.as_deref().unwrap_or("").contains("Share my YouTube sign-in"), "{:?}", t.error);
    assert!(take().is_empty());

    // 2. The cookies a browser shares, in every shape it sends them: yt-dlp reads the whole file.
    let cookies = vec![
        yt_cookie("SAPISID", "AbC/dEf-123"),
        SharedCookie { http_only: true, ..yt_cookie("__Secure-3PSID", "g.a000-xyz") },
        SharedCookie { domain: "www.youtube.com".into(), host_only: true, expires: None, ..yt_cookie("YSC", "q1w2e3") },
        SharedCookie { secure: false, ..yt_cookie("PREF", "f6=40000000&tz=Asia.Dubai") },
        SharedCookie { http_only: true, ..yt_cookie("LOGIN_INFO", "AFmmF2swRQIhAK:QUQ3MjNmeE") },
    ];
    let info = m.store_shared_sign_in("chrome", &cookies).expect("stored");
    assert_eq!(info.cookies, cookies.len());
    let file = devidm_engine::media::shared_cookies_file(m.data_dir());
    let id = download("signed-in");
    wait_for(&m, id, "download with the shared sign-in", Duration::from_secs(120), |t| t.status == TaskStatus::Completed).await;
    let got = take();
    println!("[extension] sent to the local site: {got:?}");
    assert!(!got.is_empty() && got.iter().all(|c| c.is_empty()), "YouTube cookies went to another site: {got:?}");
    // yt-dlp writes back every cookie it loaded when it finishes; all of them are there.
    let after = std::fs::read_to_string(&file).unwrap();
    println!("[extension] file after yt-dlp:\n{after}");
    for c in &cookies {
        assert!(after.contains(&format!("\t{}\t{}", c.name, c.value)), "yt-dlp dropped {}", c.name);
    }

    // 3. Choosing something else deletes the copy.
    s.media_sign_in = SignIn::Off;
    m.set_settings(s).unwrap();
    assert!(!file.exists());
    m.shutdown().await;
}

// ---------------------------------------------------------------- proxy

type Shared<T> = Arc<std::sync::Mutex<T>>;

/// Copies both ways until either side closes.
fn pipe(a: TcpStream, b: TcpStream) {
    let (mut a2, mut b2) = (a.try_clone().unwrap(), b.try_clone().unwrap());
    let t = std::thread::spawn(move || {
        let (mut a, mut b) = (a, b);
        let _ = std::io::copy(&mut a, &mut b);
        let _ = b.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut b2, &mut a2);
    let _ = a2.shutdown(Shutdown::Write);
    let _ = t.join();
}

/// The site's side: serves the files in `dir` and records, for every connection, the client's port
/// and the request line.
fn serve_recording_ports(dir: PathBuf) -> (u16, Shared<Vec<(u16, String)>>) {
    let seen: Shared<Vec<(u16, String)>> = Default::default();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let rec = seen.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let (dir, rec) = (dir.clone(), rec.clone());
            std::thread::spawn(move || {
                let mut s = s;
                let mut buf = [0u8; 8192];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let line = req.lines().next().unwrap_or("").to_string();
                rec.lock().unwrap().push((s.peer_addr().unwrap().port(), line.clone()));
                let name = line.split_whitespace().nth(1).unwrap_or("/").trim_start_matches('/').to_string();
                let ok = !name.is_empty() && !name.contains(['/', '\\']) && !name.contains("..");
                let reply = match ok.then(|| std::fs::read(dir.join(&name)).ok()).flatten() {
                    Some(body) => {
                        let ctype = if name.ends_with(".m3u8") { "application/vnd.apple.mpegurl" } else { "video/mp2t" };
                        let mut r = format!("HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
                        if !line.starts_with("HEAD ") {
                            r.extend_from_slice(&body);
                        }
                        r
                    }
                    None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                };
                let _ = s.write_all(&reply);
            });
        }
    });
    (port, seen)
}

/// What the proxies did: the local port of every connection they opened to the site, the requests
/// they carried, and how often they turned a client away for a missing or wrong password.
#[derive(Default, Debug)]
struct ProxyLog {
    ports: Vec<u16>,
    requests: Vec<String>,
    refused: usize,
}

/// An HTTP proxy (absolute-form requests) that wants `devidm` / `s3cret`.
fn http_proxy(log: Shared<ProxyLog>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for client in l.incoming().flatten() {
            let log = log.clone();
            std::thread::spawn(move || {
                let mut client = client;
                let mut head = Vec::new();
                let mut b = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && head.len() < 16384 {
                    if client.read(&mut b).unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(b[0]);
                }
                let head = String::from_utf8_lossy(&head).to_string();
                let mut lines = head.split("\r\n");
                let first = lines.next().unwrap_or("").to_string();
                let headers: Vec<&str> = lines.filter(|l| !l.is_empty()).collect();
                let authorized = headers.iter().any(|h| h.to_ascii_lowercase().starts_with("proxy-authorization:") && h.ends_with("Basic ZGV2aWRtOnMzY3JldA=="));
                if !authorized {
                    log.lock().unwrap().refused += 1;
                    let _ = client.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return;
                }
                let mut parts = first.split_whitespace();
                let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                let Some(rest) = target.strip_prefix("http://") else {
                    let _ = client.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    log.lock().unwrap().requests.push(format!("UNSUPPORTED {first}"));
                    return;
                };
                let (host, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{p}"))).unwrap_or((rest, "/".into()));
                let Ok(mut site) = TcpStream::connect(host) else { return };
                {
                    let mut l = log.lock().unwrap();
                    l.ports.push(site.local_addr().unwrap().port());
                    l.requests.push(format!("{method} {path}"));
                }
                let mut fwd = format!("{method} {path} HTTP/1.1\r\n");
                for h in &headers {
                    let lower = h.to_ascii_lowercase();
                    if !lower.starts_with("proxy-") && !lower.starts_with("connection:") {
                        fwd.push_str(&format!("{h}\r\n"));
                    }
                }
                fwd.push_str("Connection: close\r\n\r\n");
                let _ = site.write_all(fwd.as_bytes());
                let _ = std::io::copy(&mut site, &mut client);
            });
        }
    });
    port
}

/// A SOCKS5 proxy that wants `devidm` / `s3cret` (RFC 1929).
fn socks5_proxy(log: Shared<ProxyLog>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for client in l.incoming().flatten() {
            let log = log.clone();
            std::thread::spawn(move || {
                let mut c = client;
                let mut read = |n: usize| -> Option<Vec<u8>> {
                    let mut v = vec![0u8; n];
                    c.read_exact(&mut v).ok().map(|_| v)
                };
                let hello = read(2)?;
                let methods = read(hello[1] as usize)?;
                let mut c = c.try_clone().ok()?;
                if !methods.contains(&2) {
                    let _ = c.write_all(&[5, 0xFF]);
                    log.lock().unwrap().refused += 1;
                    return None;
                }
                c.write_all(&[5, 2]).ok()?;
                let mut read = |n: usize| -> Option<Vec<u8>> {
                    let mut v = vec![0u8; n];
                    c.read_exact(&mut v).ok().map(|_| v)
                };
                let ulen = read(2)?[1] as usize;
                let user = read(ulen)?;
                let plen = read(1)?[0] as usize;
                let pass = read(plen)?;
                let mut c2 = c.try_clone().ok()?;
                if user != b"devidm" || pass != b"s3cret" {
                    let _ = c2.write_all(&[1, 1]);
                    log.lock().unwrap().refused += 1;
                    return None;
                }
                c2.write_all(&[1, 0]).ok()?;
                let mut read = |n: usize| -> Option<Vec<u8>> {
                    let mut v = vec![0u8; n];
                    c2.read_exact(&mut v).ok().map(|_| v)
                };
                let req = read(4)?;
                let host = match req[3] {
                    1 => read(4)?.iter().map(|b| b.to_string()).collect::<Vec<_>>().join("."),
                    3 => {
                        let n = read(1)?[0] as usize;
                        String::from_utf8_lossy(&read(n)?).to_string()
                    }
                    _ => return None,
                };
                let p = read(2)?;
                let target = format!("{host}:{}", u16::from_be_bytes([p[0], p[1]]));
                let mut c = c.try_clone().ok()?;
                let site = TcpStream::connect(&target).ok()?;
                {
                    let mut l = log.lock().unwrap();
                    l.ports.push(site.local_addr().unwrap().port());
                    l.requests.push(format!("CONNECT {target}"));
                }
                c.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).ok()?;
                pipe(c, site);
                Some(())
            });
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs yt-dlp and FFmpeg (installed from the internet on Windows, from PATH elsewhere)"]
async fn proxy_carries_every_video_connection() {
    let (m, tools, out) = setup_or_path().await;
    let out = out.join("proxy");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();

    // A short stream (video and audio in one), plus a "live" copy: the same playlist without its
    // end, which yt-dlp hands to FFmpeg whatever the downloader setting.
    let hls = data_dir().join("hls-proxy");
    let _ = std::fs::remove_dir_all(&hls);
    std::fs::create_dir_all(&hls).unwrap();
    let st = std::process::Command::new(tools.ffmpeg.as_ref().unwrap())
        .current_dir(&hls)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=25", "-f", "lavfi", "-i", "sine=frequency=440", "-t", "6"])
        .args(["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", "50", "-c:a", "aac", "-b:a", "64k"])
        .args(["-f", "hls", "-hls_time", "2", "-hls_playlist_type", "vod", "-hls_segment_filename", "seg_%03d.ts", "vod.m3u8"])
        .status()
        .expect("run ffmpeg");
    assert!(st.success(), "ffmpeg could not build the test stream");
    let vod = std::fs::read_to_string(hls.join("vod.m3u8")).unwrap();
    let live: String = vod.lines().filter(|l| !l.starts_with("#EXT-X-ENDLIST") && !l.starts_with("#EXT-X-PLAYLIST-TYPE")).map(|l| format!("{l}\n")).collect();
    std::fs::write(hls.join("live.m3u8"), live).unwrap();

    let (site, seen) = serve_recording_ports(hls.clone());
    let url = |name: &str| format!("http://127.0.0.1:{site}/{name}.m3u8");
    let log: Shared<ProxyLog> = Default::default();
    let http = http_proxy(log.clone());
    let socks = socks5_proxy(log.clone());
    let set_proxy = |p: Option<String>| {
        let mut s = m.settings();
        s.proxy = p;
        m.set_settings(s).unwrap();
    };
    let video = |name: &str| m.add(AddRequest { url: url(name), dir: Some(out.clone()), media: Some(MediaSpec::default()), ..Default::default() }).unwrap();
    let segments_fetched = || seen.lock().unwrap().iter().filter(|(_, l)| l.contains(".ts")).count();
    // Every connection the site received was opened by one of the proxies.
    let all_through_proxies = |what: &str| {
        let ports = log.lock().unwrap().ports.clone();
        let site_saw = seen.lock().unwrap().clone();
        assert!(!site_saw.is_empty(), "{what}: the site was reached");
        let direct: Vec<_> = site_saw.iter().filter(|(p, _)| !ports.contains(p)).collect();
        assert!(direct.is_empty(), "{what}: connections went around the proxy: {direct:?}");
    };

    // 1. HTTP proxy with a password. yt-dlp inspects and downloads through it; FFmpeg records the
    //    live stream through it too. (The container's own no_proxy lists 127.0.0.1: Devidm's
    //    proxy must override that, as it does for ordinary downloads.)
    set_proxy(Some(format!("http://devidm:s3cret@127.0.0.1:{http}")));
    m.media_inspect(&url("vod"), false, Some("manual")).await.expect("inspect through the http proxy");
    assert!(log.lock().unwrap().requests.iter().any(|r| r == "GET /vod.m3u8"), "inspection went through the proxy");
    let id = video("vod");
    let t = wait_for(&m, id, "download through the http proxy", Duration::from_secs(120), |t| t.status == TaskStatus::Completed).await;
    println!("[http proxy] {:?}", t.path);
    let before = segments_fetched();
    let id = video("live");
    let start = Instant::now();
    while segments_fetched() == before {
        let t = m.list().into_iter().find(|t| t.id == id).unwrap();
        assert!(t.status != TaskStatus::Failed && start.elapsed() < Duration::from_secs(60), "FFmpeg recording through the http proxy: {:?}", t.error);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // yt-dlp and FFmpeg are both running now: the password is in neither command line.
    #[cfg(target_os = "linux")]
    {
        let mut checked = 0;
        for e in std::fs::read_dir("/proc").unwrap().flatten() {
            let Ok(cmd) = std::fs::read(e.path().join("cmdline")) else { continue };
            let cmd = String::from_utf8_lossy(&cmd).replace('\0', " ");
            if cmd.contains(&format!("127.0.0.1:{site}/live.m3u8")) {
                checked += 1;
                assert!(!cmd.contains("s3cret") && !cmd.contains(&format!("127.0.0.1:{http}")), "proxy on a command line: {cmd}");
            }
        }
        assert!(checked >= 2, "found yt-dlp and FFmpeg ({checked})");
    }
    m.remove(id, true);
    // On Windows removing the task stops yt-dlp and the FFmpeg it started. Elsewhere (not supported
    // yet) only yt-dlp is stopped, so the test stops its FFmpeg.
    if !cfg!(windows) {
        let _ = std::process::Command::new("pkill").args(["-KILL", "-f", &format!("127.0.0.1:{site}/live.m3u8")]).status();
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    all_through_proxies("http proxy");
    println!("[http proxy] {:?}", log.lock().unwrap());
    assert!(log.lock().unwrap().requests.iter().any(|r| r.starts_with("GET /seg_")), "segments came through the proxy");

    // 2. SOCKS5 proxy with a password. HLS stays in yt-dlp (on the proxy); FFmpeg can't use SOCKS,
    //    so the live stream fails clearly instead of connecting directly.
    set_proxy(Some(format!("socks5://devidm:s3cret@127.0.0.1:{socks}")));
    let id = video("vod");
    wait_for(&m, id, "download through the SOCKS proxy", Duration::from_secs(120), |t| t.status == TaskStatus::Completed).await;
    let before = segments_fetched();
    let id = video("live");
    let t = wait_for(&m, id, "live stream refused", Duration::from_secs(60), |t| t.status == TaskStatus::Failed).await;
    println!("[socks proxy] live stream: {:?}", t.error);
    assert!(t.error.as_deref().unwrap_or("").contains("FFmpeg can't use a SOCKS"), "{:?}", t.error);
    assert_eq!(segments_fetched(), before, "FFmpeg fetched nothing");
    all_through_proxies("socks proxy");
    assert!(log.lock().unwrap().requests.iter().any(|r| r.starts_with("CONNECT 127.0.0.1")));

    // 3. A wrong password, and a proxy that isn't running: clear errors, and nothing reaches the site.
    let reached = seen.lock().unwrap().len();
    set_proxy(Some(format!("http://devidm:wrong@127.0.0.1:{http}")));
    let e = m.media_inspect(&url("vod"), false, Some("manual")).await.expect_err("wrong password").to_string();
    println!("[wrong password] {e}");
    assert!(e.contains("user name and password") && !e.contains("wrong"), "{e}");
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    set_proxy(Some(format!("socks5://devidm:s3cret@127.0.0.1:{closed}")));
    let e = m.media_inspect(&url("vod"), false, Some("manual")).await.expect_err("proxy down").to_string();
    println!("[proxy down] {e}");
    assert!(e.contains("couldn't connect through the proxy set in Settings › Network"), "{e}");
    let late: Vec<_> = seen.lock().unwrap()[reached..].to_vec();
    assert!(late.is_empty(), "nothing reached the site: {late:?}");

    set_proxy(None);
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
