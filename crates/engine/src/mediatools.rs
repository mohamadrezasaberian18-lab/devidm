//! Installs and updates yt-dlp, FFmpeg and Deno inside Devidm's own data folder (`<data>/tools`).
//!
//! Every file is verified against the checksum its publisher releases alongside it before it is
//! moved into place, so a corrupted or tampered download is never installed. Nothing is
//! written outside `<data>/tools`, and nothing needs administrator rights.
//!
//! Sources: yt-dlp releases (github.com/yt-dlp/yt-dlp), the FFmpeg builds that the yt-dlp
//! project recommends and publishes (github.com/yt-dlp/FFmpeg-Builds), and Deno releases
//! (github.com/denoland/deno). yt-dlp needs a JavaScript runtime, Deno by preference, to solve
//! YouTube's JavaScript challenges; without one some YouTube formats are missing.

use crate::error::{EngineError, Result};
use crate::media::tools_dir;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const YTDLP_BASE: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
const FFMPEG_BASE: &str = "https://github.com/yt-dlp/FFmpeg-Builds/releases/latest/download";
const FFMPEG_ZIP: &str = "ffmpeg-master-latest-win64-gpl.zip";
const DENO_BASE: &str = "https://github.com/denoland/deno/releases/latest/download";
const DENO_ZIP: &str = "deno-x86_64-pc-windows-msvc.zip";

/// `(step, bytes_done, bytes_total)`.
pub type ProgressFn = Arc<dyn Fn(&str, u64, Option<u64>) + Send + Sync>;

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub yt_dlp_updated: bool,
    pub ffmpeg_updated: bool,
    pub deno_updated: bool,
}

/// Pick the checksum for `file` out of a `SHA2-256SUMS` / `checksums.sha256` style listing
/// (`<hex>  <name>` or `<hex> *<name>`).
pub fn checksum_for(listing: &str, file: &str) -> Option<String> {
    listing.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        let hash = it.next()?;
        let name = it.next()?.trim_start_matches('*');
        (name == file && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())).then(|| hash.to_ascii_lowercase())
    })
}

/// The checksum in a file that describes one release asset, as Deno publishes them. The Windows
/// one is PowerShell `Get-FileHash` output, with CRLF line ends and an upper-case hash:
/// `Algorithm : SHA256` / `Hash : <HEX>` / `Path : C:\…\<file>`. A `<hex>  <file>` line is
/// accepted too. Only a SHA-256 for exactly `file` counts.
pub fn single_checksum_for(text: &str, file: &str) -> Option<String> {
    if let Some(h) = checksum_for(text, file) {
        return Some(h);
    }
    let field = |key: &str| {
        text.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(key).then(|| v.trim())
        })
    };
    let algorithm_ok = field("Algorithm")?.eq_ignore_ascii_case("SHA256");
    let names_file = field("Path")?.rsplit(['\\', '/']).next() == Some(file);
    let hash = field("Hash")?;
    (algorithm_ok && names_file && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())).then(|| hash.to_ascii_lowercase())
}

fn sha256_of(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h)?;
    Ok(hex::encode(h.finalize()))
}

async fn fetch_text(client: &reqwest::Client, url: &str) -> Result<String> {
    let r = client.get(url).send().await?;
    if !r.status().is_success() {
        return Err(EngineError::Http(r.status().as_u16()));
    }
    Ok(r.text().await?)
}

/// Download `url` to `dest` and keep it only if its SHA-256 equals `expected`.
async fn fetch_verified(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected: &str,
    step: &str,
    progress: &ProgressFn,
) -> Result<()> {
    let part: PathBuf = dest.with_extension("part");
    let resp = client.get(url).send().await?;
    if !resp.status().is_success() {
        return Err(EngineError::Http(resp.status().as_u16()));
    }
    let total = resp.content_length();
    let mut file = std::fs::File::create(&part)?;
    let mut hasher = Sha256::new();
    let mut done = 0u64;
    let mut stream = resp.bytes_stream();
    loop {
        let next = tokio::time::timeout(Duration::from_secs(45), stream.next())
            .await
            .map_err(|_| EngineError::Stalled(45))?;
        let Some(chunk) = next else { break };
        let chunk = chunk?;
        hasher.update(&chunk);
        file.write_all(&chunk)?;
        done += chunk.len() as u64;
        progress(step, done, total);
    }
    file.flush()?;
    drop(file);
    let actual = hex::encode(hasher.finalize());
    if actual != expected {
        let _ = std::fs::remove_file(&part);
        return Err(EngineError::ChecksumMismatch { expected: expected.to_string(), actual });
    }
    std::fs::rename(&part, dest)?;
    Ok(())
}

/// Copy the archive entries that `pick` names into `dir`, each under the fixed name `pick` gives
/// it. No path from inside the archive is ever used, so a hostile archive cannot write elsewhere.
/// Returns how many files were written.
fn extract_fixed(zip_path: &Path, dir: &Path, what: &str, pick: impl Fn(&str) -> Option<&'static str>) -> Result<usize> {
    let file = std::fs::File::open(zip_path)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| EngineError::Media(format!("the {what} archive is unreadable: {e}")))?;
    let mut found = 0;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| EngineError::Media(e.to_string()))?;
        let Some(target) = pick(&entry.name().replace('\\', "/")) else { continue };
        let part = dir.join(format!("{target}.part"));
        let mut out = std::fs::File::create(&part)?;
        std::io::copy(&mut entry, &mut out)?;
        out.flush()?;
        drop(out);
        std::fs::rename(&part, dir.join(target))?;
        found += 1;
    }
    Ok(found)
}

/// Pull `bin/ffmpeg.exe` and `bin/ffprobe.exe` out of the archive.
fn extract_ffmpeg(zip_path: &Path, dir: &Path) -> Result<()> {
    let found = extract_fixed(zip_path, dir, "FFmpeg", |name| {
        if name.ends_with("/bin/ffmpeg.exe") {
            Some("ffmpeg.exe")
        } else if name.ends_with("/bin/ffprobe.exe") {
            Some("ffprobe.exe")
        } else {
            None
        }
    })?;
    if found < 2 {
        return Err(EngineError::Media("the FFmpeg archive did not contain ffmpeg.exe and ffprobe.exe".into()));
    }
    Ok(())
}

/// Pull `deno.exe` (the archive's only file, at its root) out of the archive.
fn extract_deno(zip_path: &Path, dir: &Path) -> Result<()> {
    if extract_fixed(zip_path, dir, "Deno", |name| (name == "deno.exe").then_some("deno.exe"))? != 1 {
        return Err(EngineError::Media("the Deno archive did not contain deno.exe".into()));
    }
    Ok(())
}

/// Install or update Deno in `dir`, verified against the checksum Deno publishes for the release.
/// Skips the download when the installed copy came from the current release. Returns whether it
/// downloaded anything. It always fetches the Windows build; it is not limited to Windows so the
/// real release can be checked by tests on any machine.
pub async fn install_deno(client: &reqwest::Client, dir: &Path, progress: &ProgressFn) -> Result<bool> {
    progress("Checking Deno", 0, None);
    let sums = fetch_text(client, &format!("{DENO_BASE}/{DENO_ZIP}.sha256sum")).await?;
    let want = single_checksum_for(&sums, DENO_ZIP).ok_or_else(|| EngineError::Media("no checksum published for Deno".into()))?;
    let stamp = dir.join("deno.sha256");
    let current = std::fs::read_to_string(&stamp).ok().map(|s| s.trim().to_string());
    if dir.join("deno.exe").is_file() && current.as_deref() == Some(want.as_str()) {
        return Ok(false);
    }
    let zip_path = dir.join("deno-download.zip");
    fetch_verified(client, &format!("{DENO_BASE}/{DENO_ZIP}"), &zip_path, &want, "Downloading Deno", progress).await?;
    progress("Installing Deno", 0, None);
    let (z, d) = (zip_path.clone(), dir.to_path_buf());
    tokio::task::spawn_blocking(move || extract_deno(&z, &d))
        .await
        .map_err(|e| EngineError::Media(e.to_string()))??;
    let _ = std::fs::remove_file(&zip_path);
    std::fs::write(&stamp, &want)?;
    Ok(true)
}

/// Install or update yt-dlp, FFmpeg and Deno. Skips a download when the installed file already
/// matches the publisher's current checksum.
pub async fn install(client: &reqwest::Client, data_dir: &Path, progress: ProgressFn) -> Result<Report> {
    if !cfg!(windows) {
        return Err(EngineError::Media("the automatic tool installer supports Windows only".into()));
    }
    let dir = tools_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    let mut report = Report::default();

    progress("Checking yt-dlp", 0, None);
    let sums = fetch_text(client, &format!("{YTDLP_BASE}/SHA2-256SUMS")).await?;
    let want = checksum_for(&sums, "yt-dlp.exe").ok_or_else(|| EngineError::Media("no checksum published for yt-dlp.exe".into()))?;
    let ytdlp = dir.join("yt-dlp.exe");
    if sha256_of(&ytdlp).ok().as_deref() != Some(want.as_str()) {
        fetch_verified(client, &format!("{YTDLP_BASE}/yt-dlp.exe"), &ytdlp, &want, "Downloading yt-dlp", &progress).await?;
        report.yt_dlp_updated = true;
    }

    progress("Checking FFmpeg", 0, None);
    let sums = fetch_text(client, &format!("{FFMPEG_BASE}/checksums.sha256")).await?;
    let want = checksum_for(&sums, FFMPEG_ZIP).ok_or_else(|| EngineError::Media("no checksum published for the FFmpeg build".into()))?;
    let stamp = dir.join("ffmpeg.sha256");
    let installed = dir.join("ffmpeg.exe").is_file() && dir.join("ffprobe.exe").is_file();
    if !installed || std::fs::read_to_string(&stamp).ok().map(|s| s.trim().to_string()).as_deref() != Some(want.as_str()) {
        let zip_path = dir.join("ffmpeg-download.zip");
        fetch_verified(client, &format!("{FFMPEG_BASE}/{FFMPEG_ZIP}"), &zip_path, &want, "Downloading FFmpeg", &progress).await?;
        progress("Installing FFmpeg", 0, None);
        let (z, d) = (zip_path.clone(), dir.clone());
        tokio::task::spawn_blocking(move || extract_ffmpeg(&z, &d))
            .await
            .map_err(|e| EngineError::Media(e.to_string()))??;
        let _ = std::fs::remove_file(&zip_path);
        std::fs::write(&stamp, &want)?;
        report.ffmpeg_updated = true;
    }

    // Last, so a Deno problem never stands in the way of yt-dlp and FFmpeg, which are enough
    // for most sites.
    report.deno_updated = install_deno(client, &dir, &progress).await.map_err(|e| {
        EngineError::Media(format!(
            "yt-dlp and FFmpeg are ready, but Deno could not be installed ({e}). Videos still download; YouTube may offer fewer qualities. Try again in Settings › Video tools."
        ))
    })?;
    progress("Ready", 1, Some(1));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_checksums_in_both_listing_styles() {
        let h = "a".repeat(64);
        let g = "B".repeat(64);
        let list = format!("{h}  yt-dlp\n{g} *yt-dlp.exe\nnotahash  other\n");
        assert_eq!(checksum_for(&list, "yt-dlp.exe"), Some("b".repeat(64)));
        assert_eq!(checksum_for(&list, "yt-dlp"), Some(h));
        assert_eq!(checksum_for(&list, "other"), None);
        assert_eq!(checksum_for(&list, "missing"), None);
    }

    #[test]
    fn extraction_uses_fixed_names_only() {
        // A hostile archive with path-traversal names must not write anywhere but the tools dir.
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("evil.zip");
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut w = zip::ZipWriter::new(f);
            let o = zip::write::SimpleFileOptions::default();
            w.start_file("../../evil.txt", o).unwrap();
            w.write_all(b"x").unwrap();
            w.start_file("build/bin/ffmpeg.exe", o).unwrap();
            w.write_all(b"FF").unwrap();
            w.start_file("build/bin/ffprobe.exe", o).unwrap();
            w.write_all(b"FP").unwrap();
            w.finish().unwrap();
        }
        let out = tmp.path().join("tools");
        std::fs::create_dir_all(&out).unwrap();
        extract_ffmpeg(&zip_path, &out).unwrap();
        assert_eq!(std::fs::read(out.join("ffmpeg.exe")).unwrap(), b"FF");
        assert_eq!(std::fs::read(out.join("ffprobe.exe")).unwrap(), b"FP");
        assert!(!tmp.path().join("evil.txt").exists());
        assert!(!tmp.path().parent().unwrap().join("evil.txt").exists());
    }

    /// The exact bytes of the checksum file Deno published for its Windows build (2026-12-12).
    const DENO_SUM: &str = "\r\nAlgorithm : SHA256\r\nHash      : EFDEB5D780FABA02B4AF2DDDAAAE6B360C188F97F0E43774DF56E0240B7AEADE\r\nPath      : C:\\a\\deno\\deno\\target\\release\\deno-x86_64-pc-windows-msvc.zip\r\n\r\n";

    #[test]
    fn reads_denos_powershell_checksum_file() {
        assert_eq!(
            single_checksum_for(DENO_SUM, DENO_ZIP).as_deref(),
            Some("efdeb5d780faba02b4af2dddaaae6b360c188f97f0e43774df56e0240b7aeade")
        );
        assert_eq!(single_checksum_for(DENO_SUM, "deno-x86_64-unknown-linux-gnu.zip"), None, "a checksum for another file");
        assert_eq!(single_checksum_for(&DENO_SUM.replace("SHA256", "SHA1"), DENO_ZIP), None, "only SHA-256 counts");
        assert_eq!(single_checksum_for(&DENO_SUM.replace("EFDEB5D7", "EFDEB5"), DENO_ZIP), None, "a short hash");
        assert_eq!(single_checksum_for("Hash : abc\nPath : x.zip", DENO_ZIP), None);
        let h = "c".repeat(64);
        assert_eq!(single_checksum_for(&format!("{h}  {DENO_ZIP}\n"), DENO_ZIP), Some(h), "the usual one-line format too");
    }

    #[test]
    fn deno_extraction_takes_only_the_root_deno_exe() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("deno.zip");
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut w = zip::ZipWriter::new(f);
            let o = zip::write::SimpleFileOptions::default();
            for (name, body) in [("../deno.exe", b"up" as &[u8]), ("sub/deno.exe", b"sub"), ("deno.exe", b"MZdeno"), ("calc.exe", b"no")] {
                w.start_file(name, o).unwrap();
                w.write_all(body).unwrap();
            }
            w.finish().unwrap();
        }
        let out = tmp.path().join("tools");
        std::fs::create_dir_all(&out).unwrap();
        extract_deno(&zip_path, &out).unwrap();
        assert_eq!(std::fs::read(out.join("deno.exe")).unwrap(), b"MZdeno");
        let names: Vec<_> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("deno.exe")], "nothing else is written");
        assert!(!tmp.path().join("deno.exe").exists() && !tmp.path().join("sub").exists());

        let empty = tmp.path().join("empty.zip");
        zip::ZipWriter::new(std::fs::File::create(&empty).unwrap()).finish().unwrap();
        assert!(extract_deno(&empty, &out).unwrap_err().to_string().contains("did not contain deno.exe"));
    }
}
