//! Installs and updates yt-dlp and FFmpeg inside Devidm's own data folder (`<data>/tools`).
//!
//! Every file is verified against the checksum its publisher releases alongside it before it is
//! moved into place, so a corrupted or tampered download is never installed. Nothing is
//! written outside `<data>/tools`, and nothing needs administrator rights.
//!
//! Sources: yt-dlp releases (github.com/yt-dlp/yt-dlp) and the FFmpeg builds that the yt-dlp
//! project recommends and publishes (github.com/yt-dlp/FFmpeg-Builds).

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

/// `(step, bytes_done, bytes_total)`.
pub type ProgressFn = Arc<dyn Fn(&str, u64, Option<u64>) + Send + Sync>;

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub yt_dlp_updated: bool,
    pub ffmpeg_updated: bool,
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

/// Pull `bin/ffmpeg.exe` and `bin/ffprobe.exe` out of the archive. Output names are fixed;
/// no path from inside the archive is ever used, so a hostile archive cannot write elsewhere.
fn extract_ffmpeg(zip_path: &Path, dir: &Path) -> Result<()> {
    let file = std::fs::File::open(zip_path)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| EngineError::Media(format!("FFmpeg archive is unreadable: {e}")))?;
    let mut found = 0;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| EngineError::Media(e.to_string()))?;
        let name = entry.name().replace('\\', "/");
        let target = if name.ends_with("/bin/ffmpeg.exe") {
            "ffmpeg.exe"
        } else if name.ends_with("/bin/ffprobe.exe") {
            "ffprobe.exe"
        } else {
            continue;
        };
        let part = dir.join(format!("{target}.part"));
        let mut out = std::fs::File::create(&part)?;
        std::io::copy(&mut entry, &mut out)?;
        out.flush()?;
        drop(out);
        std::fs::rename(&part, dir.join(target))?;
        found += 1;
    }
    if found < 2 {
        return Err(EngineError::Media("the FFmpeg archive did not contain ffmpeg.exe and ffprobe.exe".into()));
    }
    Ok(())
}

/// Install or update both tools. Skips a download when the installed file already matches the
/// publisher's current checksum.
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
}
