//! Filesystem helpers: safe filenames, conflict-free paths, positional writes, atomic JSON.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub const PART_EXT: &str = "devidm-part";
pub const META_EXT: &str = "devidm-meta";

const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2",
    "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Turn untrusted server/browser supplied names into a single safe path component.
/// Strips separators (no path traversal), control chars, Windows-reserved names and
/// trailing dots/spaces, and caps the length while keeping the extension.
pub fn sanitize_filename(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            // Bidi overrides can disguise "exe.pdf" as "fdp.exe" — drop them.
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => '_',
            c => c,
        })
        .collect();
    let mut s = replaced.trim().trim_end_matches(['.', ' ']).trim_start_matches(['.', ' ']).to_string();
    if s.is_empty() {
        s = "download".to_string();
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.trim()) {
        s = format!("_{s}");
    }
    const MAX: usize = 180;
    if s.chars().count() > MAX {
        let (stem, ext) = split_ext(&s);
        let ext_len = ext.map(|e| e.chars().count() + 1).unwrap_or(0).min(20);
        let keep: String = stem.chars().take(MAX - ext_len).collect();
        s = match ext {
            Some(e) if ext_len < 20 => format!("{keep}.{e}"),
            _ => keep,
        };
    }
    s
}

pub fn split_ext(name: &str) -> (&str, Option<&str>) {
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => (&name[..i], Some(&name[i + 1..])),
        _ => (name, None),
    }
}

/// `dir/name`, or `dir/name (1).ext`, `(2)`… — never an existing file nor an in-progress part file.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let (stem, ext) = split_ext(name);
    for i in 0u32.. {
        let candidate = if i == 0 {
            name.to_string()
        } else {
            match ext {
                Some(e) => format!("{stem} ({i}).{e}"),
                None => format!("{stem} ({i})"),
            }
        };
        let p = dir.join(&candidate);
        // A dangling symlink also owns its name. Following it here would loop on
        // create_new(AlreadyExists), or inadvertently reuse somebody else's path.
        if p.symlink_metadata().is_err()
            && part_path_for(&p).symlink_metadata().is_err()
            && meta_path_for(&p).symlink_metadata().is_err()
        {
            return p;
        }
    }
    unreachable!()
}

/// Atomically claim the partial file. Another worker can pick the very same server
/// filename between a unique_path check and opening it, especially in a batch.
pub(crate) fn reserve_part(dir: &Path, name: &str) -> io::Result<(PathBuf, File)> {
    loop {
        let path = unique_path(dir, name);
        match File::options().create_new(true).read(true).write(true).open(part_path_for(&path)) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Publish without replacing a file that arrived while this job was running.
pub(crate) fn finish_part(part: &Path, requested: &Path) -> io::Result<PathBuf> {
    let dir = requested.parent().unwrap_or_else(|| Path::new("."));
    let name = requested.file_name().unwrap_or_default().to_string_lossy();
    let mut dest = requested.to_owned();
    loop {
        match move_new(part, &dest) {
            Ok(()) => return Ok(dest),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => dest = unique_path(dir, &name),
            Err(e) => return Err(e),
        }
    }
}

#[cfg(windows)]
fn move_new(part: &Path, dest: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (from, to) = (wide(part), wide(dest));
    // Both UTF-16 paths are NUL-terminated and live for the duration of this call.
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn move_new(part: &Path, dest: &Path) -> io::Result<()> {
    std::fs::hard_link(part, dest)?;
    let _ = std::fs::remove_file(part);
    Ok(())
}

pub fn part_path_for(final_path: &Path) -> PathBuf {
    let mut s = final_path.as_os_str().to_os_string();
    s.push(".");
    s.push(PART_EXT);
    PathBuf::from(s)
}

pub fn meta_path_for(final_path: &Path) -> PathBuf {
    let mut s = final_path.as_os_str().to_os_string();
    s.push(".");
    s.push(META_EXT);
    PathBuf::from(s)
}

/// Write the whole buffer at `offset` without moving a shared cursor; safe to call
/// concurrently on the same handle from several threads.
pub fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_write(file, buf, offset)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::write_at(file, buf, offset)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write buffer"));
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

/// Crash-safe write: temp file + fsync + rename over the target.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// File extensions that run code when opened. Used to warn before opening, never to auto-run.
pub fn is_executable_name(name: &str) -> bool {
    const EXEC: &[&str] = &[
        "exe", "msi", "msix", "bat", "cmd", "com", "scr", "ps1", "vbs", "js", "jse", "wsf", "hta", "lnk", "pif", "reg",
        "cpl", "jar", "appx", "dll",
    ];
    split_ext(name).1.map(|e| EXEC.contains(&e.to_ascii_lowercase().as_str())).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_traversal_and_reserved() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(sanitize_filename("..\\..\\win.ini"), "_.._win.ini");
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename("nul"), "_nul");
        assert_eq!(sanitize_filename("  report.pdf. . "), "report.pdf");
        assert_eq!(sanitize_filename(""), "download");
        assert_eq!(sanitize_filename("a\u{202E}fdp.exe"), "a_fdp.exe");
        assert_eq!(sanitize_filename("a:b*c?.zip"), "a_b_c_.zip");
    }

    #[test]
    fn long_names_keep_extension() {
        let long = format!("{}.iso", "x".repeat(400));
        let s = sanitize_filename(&long);
        assert!(s.ends_with(".iso"));
        assert!(s.chars().count() <= 180);
    }

    #[test]
    fn unique_path_increments() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.zip"), b"x").unwrap();
        std::fs::write(dir.path().join("a (1).zip.devidm-part"), b"x").unwrap();
        assert_eq!(unique_path(dir.path(), "a.zip"), dir.path().join("a (2).zip"));
    }
}
