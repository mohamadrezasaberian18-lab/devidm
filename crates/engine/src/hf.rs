//! Hugging Face model and dataset downloads.
//!
//! Lists a repository's files through the public API, groups them into useful choices (one GGUF
//! quantisation, the safetensors weights, config and tokenizer files…), and turns the chosen files
//! into ordinary download tasks. Large (LFS) files carry a SHA-256 in the listing, which becomes
//! the task's expected checksum, so the engine verifies every weight file after download.
//!
//! The access token (for gated or private repositories) is sent only to the Hugging Face endpoint:
//! the file URLs always point there, `Authorization` is dropped by the HTTP client on redirects to
//! other hosts (the CDN), and paging links that point anywhere else are refused.

use crate::{EngineError, Result};
use serde::Serialize;
use serde_json::Value;

pub const DEFAULT_ENDPOINT: &str = "https://huggingface.co";
const MAX_FILES: usize = 20_000;
const MAX_PAGES: usize = 100;

/// The API endpoint. Tests may point it at a local server; release builds never read the variable.
pub fn endpoint() -> String {
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("DEVIDM_HF_ENDPOINT") {
        let v = v.trim().trim_end_matches('/').to_string();
        if v.starts_with("http://127.0.0.1") || v.starts_with("https://") {
            return v;
        }
    }
    DEFAULT_ENDPOINT.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoRef {
    /// "owner/name", or a single name for the few legacy top-level repositories.
    pub id: String,
    pub revision: String,
    pub dataset: bool,
}

impl RepoRef {
    fn api_kind(&self) -> &'static str {
        if self.dataset {
            "datasets"
        } else {
            "models"
        }
    }
    fn web_prefix(&self) -> &'static str {
        if self.dataset {
            "datasets/"
        } else {
            ""
        }
    }
    /// Round-trips through `parse_repo`, keeping the revision.
    pub fn id_with_revision(&self) -> String {
        let ds = if self.dataset { "datasets/" } else { "" };
        if self.revision == "main" {
            format!("{ds}{}", self.id)
        } else {
            format!("{ds}{}/tree/{}", self.id, self.revision.replace('/', "%2F"))
        }
    }

    /// Folder name for this repository: `owner__name`.
    pub fn folder_name(&self) -> String {
        self.id.replace('/', "__")
    }
}

fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && s != "."
        && s != ".."
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn valid_revision(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.contains("..")
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
}

/// Accepts `owner/name`, a `huggingface.co` (or `hf.co`) page, tree, blob or resolve link, and the
/// `datasets/` form. Anything else is refused.
pub fn parse_repo(input: &str) -> Result<RepoRef> {
    let bad = || EngineError::Hf("That is not a Hugging Face model address. Use owner/name or a huggingface.co link.".into());
    let mut s = input.trim().trim_matches(|c| c == '"' || c == '\'');
    for p in ["https://", "http://"] {
        if let Some(r) = s.strip_prefix(p) {
            s = r;
            let host_end = s.find('/').unwrap_or(s.len());
            let host = s[..host_end].to_ascii_lowercase();
            let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
            if host != "huggingface.co" && host != "hf.co" {
                return Err(bad());
            }
            s = s[host_end..].trim_start_matches('/');
            break;
        }
    }
    let s = s.split(['?', '#']).next().unwrap_or("");
    let mut parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
    let dataset = parts.first() == Some(&"datasets");
    if dataset {
        parts.remove(0);
    }
    if parts.is_empty() {
        return Err(bad());
    }
    // `name` alone is a legacy top-level repo; otherwise owner/name.
    let (id, rest) = if parts.len() >= 2 && !matches!(parts[1], "tree" | "blob" | "resolve") {
        (format!("{}/{}", parts[0], parts[1]), &parts[2..])
    } else {
        (parts[0].to_string(), &parts[1..])
    };
    if !id.split('/').all(valid_segment) {
        return Err(bad());
    }
    let mut revision = "main".to_string();
    if let [kind, rev, ..] = rest {
        if matches!(*kind, "tree" | "blob" | "resolve") {
            let rev = rev.replace("%2F", "/").replace("%2f", "/");
            if !valid_revision(&rev) {
                return Err(bad());
            }
            revision = rev;
        }
    }
    Ok(RepoRef { id, revision, dataset })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    Gguf,
    Safetensors,
    /// config.json, tokenizer files, generation config…
    Config,
    Other,
}

#[derive(Debug, Clone, Serialize)]
pub struct HfFile {
    pub path: String,
    pub size: u64,
    /// From the listing; present only for large (LFS) files.
    pub sha256: Option<String>,
    pub kind: FileKind,
    /// GGUF quantisation such as `Q4_K_M`, shard numbers removed.
    pub quant: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Preset {
    pub label: String,
    pub paths: Vec<String>,
    pub bytes: u64,
}

/// Result of queuing files.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Added {
    pub ids: Vec<u64>,
    pub bytes: u64,
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Inspection {
    pub repo: RepoRef,
    pub files: Vec<HfFile>,
    pub presets: Vec<Preset>,
    pub total_bytes: u64,
}

/// Strips `-00001-of-00003` from a GGUF file stem.
fn strip_shard(stem: &str) -> String {
    let b = stem.as_bytes();
    // pattern: -DDDDD-of-DDDDD at the end
    if b.len() > 15 {
        let t = &stem[stem.len() - 15..];
        let tb = t.as_bytes();
        if tb[0] == b'-' && tb[1..6].iter().all(u8::is_ascii_digit) && &t[6..10] == "-of-" && tb[10..].iter().all(u8::is_ascii_digit) {
            return stem[..stem.len() - 15].to_string();
        }
    }
    stem.to_string()
}

/// `model-Q4_K_M.gguf` → `Q4_K_M`, `x.f16.gguf` → `F16`, `IQ3_XS` → `IQ3_XS`.
pub fn quant_of(file_name: &str) -> Option<String> {
    let stem = file_name.rsplit('/').next().unwrap_or(file_name);
    let stem = stem.strip_suffix(".gguf").or_else(|| stem.strip_suffix(".GGUF")).unwrap_or(stem);
    let stem = strip_shard(stem).to_ascii_uppercase();
    let chars: Vec<char> = stem.chars().collect();
    let boundary = |i: usize| i == 0 || !chars[i - 1].is_ascii_alphanumeric();
    for i in 0..chars.len() {
        if !boundary(i) {
            continue;
        }
        let rest: String = chars[i..].iter().collect();
        let (lead, digit_at) = if rest.starts_with("IQ") { (2, 2) } else if rest.starts_with('Q') { (1, 1) } else { (0, 0) };
        if lead > 0 && rest.chars().nth(digit_at).is_some_and(|c| c.is_ascii_digit()) {
            let q: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            return Some(q.trim_end_matches('_').to_string());
        }
        for t in ["BF16", "F16", "F32"] {
            if let Some(after) = rest.strip_prefix(t) {
                if after.chars().next().is_none_or(|c| !c.is_ascii_alphanumeric()) {
                    return Some(t.to_string());
                }
            }
        }
    }
    None
}

fn kind_of(path: &str) -> FileKind {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    if name.ends_with(".gguf") {
        FileKind::Gguf
    } else if name.ends_with(".safetensors") {
        FileKind::Safetensors
    } else if name.ends_with(".json") || name.ends_with(".txt") || name.ends_with(".model") || name.ends_with(".jinja") || name == "merges.txt" {
        FileKind::Config
    } else {
        FileKind::Other
    }
}

/// Safe relative path inside a repository: no empty, `.`/`..`, drive or separator tricks.
pub fn safe_relative(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 400
        && !path.starts_with('/')
        && path.split('/').all(|c| {
            !c.is_empty() && c != "." && c != ".." && !c.contains(['\\', ':', '\0']) && !c.chars().any(|ch| ch.is_control()) && !c.ends_with(['.', ' '])
        })
}

fn percent_encode_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The direct download address of one file.
pub fn file_url(endpoint: &str, repo: &RepoRef, path: &str) -> String {
    let rev = repo.revision.replace('/', "%2F");
    let p: Vec<String> = path.split('/').map(percent_encode_segment).collect();
    format!("{endpoint}/{}{}/resolve/{rev}/{}", repo.web_prefix(), repo.id, p.join("/"))
}

/// Builds the file list and the choices offered to the user from raw API entries.
pub fn build_inspection(repo: RepoRef, entries: &[Value]) -> Inspection {
    let mut files: Vec<HfFile> = entries
        .iter()
        .filter(|e| e.get("type").and_then(Value::as_str) == Some("file"))
        .filter_map(|e| {
            let path = e.get("path")?.as_str()?.to_string();
            if !safe_relative(&path) {
                return None;
            }
            let lfs = e.get("lfs");
            let size = lfs.and_then(|l| l.get("size")).or_else(|| e.get("size")).and_then(Value::as_u64).unwrap_or(0);
            let sha256 = lfs
                .and_then(|l| l.get("oid"))
                .and_then(Value::as_str)
                .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
                .map(str::to_ascii_lowercase);
            let kind = kind_of(&path);
            let quant = (kind == FileKind::Gguf).then(|| quant_of(&path)).flatten();
            Some(HfFile { path, size, sha256, kind, quant })
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let total_bytes = files.iter().map(|f| f.size).sum();

    let sum = |paths: &[String]| files.iter().filter(|f| paths.contains(&f.path)).map(|f| f.size).sum::<u64>();
    let mut presets = Vec::new();
    // One preset per GGUF quantisation (all shards together), smallest first.
    let mut quants: Vec<(String, Vec<String>)> = Vec::new();
    for f in files.iter().filter(|f| f.kind == FileKind::Gguf) {
        let q = f.quant.clone().unwrap_or_else(|| strip_shard(f.path.rsplit('/').next().unwrap_or(&f.path).trim_end_matches(".gguf")));
        match quants.iter_mut().find(|(k, _)| *k == q) {
            Some((_, v)) => v.push(f.path.clone()),
            None => quants.push((q, vec![f.path.clone()])),
        }
    }
    quants.sort_by_key(|(_, p)| sum(p));
    let configs: Vec<String> = files.iter().filter(|f| f.kind == FileKind::Config).map(|f| f.path.clone()).collect();
    let safes: Vec<String> = files.iter().filter(|f| f.kind == FileKind::Safetensors).map(|f| f.path.clone()).collect();
    for (q, paths) in quants {
        let bytes = sum(&paths);
        presets.push(Preset { label: format!("GGUF · {q}"), paths, bytes });
    }
    if !safes.is_empty() {
        let mut paths = safes.clone();
        paths.extend(configs.iter().cloned());
        let bytes = sum(&paths);
        presets.push(Preset { label: "Safetensors weights + config & tokenizer".into(), paths, bytes });
    }
    if !configs.is_empty() {
        presets.push(Preset { label: "Config & tokenizer only".into(), bytes: sum(&configs), paths: configs });
    }
    let all: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    presets.push(Preset { label: "All files".into(), paths: all, bytes: total_bytes });
    Inspection { repo, files, presets, total_bytes }
}

fn next_link(headers: &reqwest::header::HeaderMap, endpoint: &str) -> Option<String> {
    let link = headers.get(reqwest::header::LINK)?.to_str().ok()?;
    for part in link.split(',') {
        if part.contains("rel=\"next\"") {
            let url = part.split(';').next()?.trim().trim_start_matches('<').trim_end_matches('>');
            // Never follow a paging link to another host: the token would go with it.
            if url.starts_with(&format!("{endpoint}/")) {
                return Some(url.to_string());
            }
            return None;
        }
    }
    None
}

fn explain_status(status: reqwest::StatusCode, has_token: bool) -> EngineError {
    use reqwest::StatusCode as S;
    EngineError::Hf(match status {
        S::UNAUTHORIZED | S::FORBIDDEN => {
            if has_token {
                "Hugging Face refused the access token for this repository. It may be gated and need its terms accepted on the website, or the token lacks permission.".into()
            } else {
                "Repository not found, or it is gated or private. If it exists, accept its terms on huggingface.co and add an access token.".into()
            }
        }
        S::NOT_FOUND => "Repository or revision not found (private repositories also appear as not found without a token).".into(),
        S::TOO_MANY_REQUESTS => "Hugging Face is rate limiting requests. Wait a minute and try again.".into(),
        s => format!("Hugging Face answered {s}."),
    })
}

/// Lists a repository's files (every page) and builds the choices.
pub async fn inspect(client: &reqwest::Client, endpoint: &str, repo: &RepoRef, token: Option<&str>) -> Result<Inspection> {
    let rev = repo.revision.replace('/', "%2F");
    let mut url = format!("{endpoint}/api/{}/{}/tree/{rev}?recursive=true", repo.api_kind(), repo.id);
    let mut entries: Vec<Value> = Vec::new();
    for _ in 0..MAX_PAGES {
        let mut rq = client.get(&url).header(reqwest::header::ACCEPT, "application/json");
        if let Some(t) = token.filter(|t| !t.is_empty()) {
            rq = rq.bearer_auth(t);
        }
        let resp = rq.send().await?;
        if !resp.status().is_success() {
            return Err(explain_status(resp.status(), token.is_some_and(|t| !t.is_empty())));
        }
        let next = next_link(resp.headers(), endpoint);
        let unreadable = || EngineError::Hf("Hugging Face sent an unreadable file list.".into());
        if resp.content_length().is_some_and(|n| n > 32 * 1024 * 1024) {
            return Err(unreadable());
        }
        let body = resp.bytes().await?;
        if body.len() > 32 * 1024 * 1024 {
            return Err(unreadable());
        }
        let page: Value = serde_json::from_slice(&body).map_err(|_| unreadable())?;
        match page {
            Value::Array(a) => entries.extend(a),
            _ => return Err(EngineError::Hf("Hugging Face sent an unexpected file list.".into())),
        }
        if entries.len() > MAX_FILES {
            return Err(EngineError::Hf(format!("This repository has more than {MAX_FILES} files; choose specific files instead.")));
        }
        match next {
            Some(n) => url = n,
            None => break,
        }
    }
    let ins = build_inspection(repo.clone(), &entries);
    if ins.files.is_empty() {
        return Err(EngineError::Hf("This repository has no files.".into()));
    }
    Ok(ins)
}

/// `Authorization` header for a task, only when a token is given.
pub fn auth_headers(token: Option<&str>) -> Vec<(String, String)> {
    match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => vec![("Authorization".to_string(), format!("Bearer {t}"))],
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn r(s: &str) -> RepoRef {
        parse_repo(s).unwrap()
    }

    #[test]
    fn repository_addresses() {
        assert_eq!(r("ggml-org/tiny-llamas"), RepoRef { id: "ggml-org/tiny-llamas".into(), revision: "main".into(), dataset: false });
        assert_eq!(r("https://huggingface.co/meta-llama/Llama-3.2-1B/tree/dev").revision, "dev");
        assert_eq!(r("https://huggingface.co/a/b/blob/main/config.json").id, "a/b");
        assert_eq!(r("https://hf.co/a/b?x=1#y").id, "a/b");
        assert_eq!(r("https://huggingface.co/a/b/resolve/refs%2Fpr%2F1/x.bin").revision, "refs/pr/1");
        assert!(r("https://huggingface.co/datasets/o/n").dataset);
        assert_eq!(r("gpt2").id, "gpt2");
        for bad in ["https://evil.com/a/b", "https://huggingface.co.evil.com/a/b", "a/../b", "", "https://huggingface.co/", "a b/c", "a/b/tree/../x", "http://127.0.0.1/a/b"] {
            assert!(parse_repo(bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn quantisation_names() {
        assert_eq!(quant_of("Llama-3.2-1B-Instruct-Q4_K_M.gguf").as_deref(), Some("Q4_K_M"));
        assert_eq!(quant_of("stories15M-q4_0.gguf").as_deref(), Some("Q4_0"));
        assert_eq!(quant_of("model.IQ3_XS.gguf").as_deref(), Some("IQ3_XS"));
        assert_eq!(quant_of("m-Q8_0-00001-of-00003.gguf").as_deref(), Some("Q8_0"));
        assert_eq!(quant_of("llama.f16.gguf").as_deref(), Some("F16"));
        assert_eq!(quant_of("llama-BF16.gguf").as_deref(), Some("BF16"));
        assert_eq!(quant_of("stories15M.gguf"), None);
        assert_eq!(quant_of("Qwen2-7B.gguf"), None, "a name starting with Q is not a quantisation");
    }

    #[test]
    fn download_addresses_are_encoded() {
        let repo = r("o/n");
        assert_eq!(file_url("https://huggingface.co", &repo, "sub dir/a+b#c.bin"), "https://huggingface.co/o/n/resolve/main/sub%20dir/a%2Bb%23c.bin");
        let mut pr = repo.clone();
        pr.revision = "refs/pr/1".into();
        assert!(file_url("https://huggingface.co", &pr, "x").contains("/resolve/refs%2Fpr%2F1/x"));
        let ds = r("datasets/o/n");
        assert!(file_url("https://huggingface.co", &ds, "x").contains("/datasets/o/n/resolve/"));
    }

    #[test]
    fn hostile_paths_are_dropped() {
        for p in ["../x", "a/../b", "/abs", "C:/x", "a\\b", "a//b", "con:x", "", "a/./b", "trail."] {
            assert!(!safe_relative(p), "{p:?}");
        }
        assert!(safe_relative("onnx/model_quantized.onnx"));
    }

    #[test]
    fn choices_from_a_real_shaped_listing() {
        let sha = "6151b1929d7f5aa3385d9ddef3393e55587c0a55de661562322bc51dfda93a04";
        let entries = vec![
            json!({"type":"directory","path":"onnx"}),
            json!({"type":"file","oid":"x","size":29,"path":"README.md"}),
            json!({"type":"file","oid":"x","size":807,"path":"config.json"}),
            json!({"type":"file","oid":"x","size":100,"lfs":{"oid":sha,"size":19077344},"path":"m-q4_0.gguf"}),
            json!({"type":"file","oid":"x","size":100,"lfs":{"oid":"2eda49203f2f044f3dddf29a7dd7cc861ef5a0340f518a19613d73ba6d9c06b6","size":26671328},"path":"m-q8_0.gguf"}),
            json!({"type":"file","oid":"x","size":1,"lfs":{"oid":"abc","size":453864},"path":"model.safetensors"}),
            json!({"type":"file","size":5,"path":"../evil.bin"}),
        ];
        let i = build_inspection(r("o/n"), &entries);
        assert_eq!(i.files.len(), 5, "directory and hostile path are dropped");
        let q4 = i.files.iter().find(|f| f.path == "m-q4_0.gguf").unwrap();
        assert_eq!(q4.size, 19_077_344, "uses the real LFS size, not the pointer size");
        assert_eq!(q4.sha256.as_deref(), Some(sha));
        let st = i.files.iter().find(|f| f.path == "model.safetensors").unwrap();
        assert_eq!(st.sha256, None, "a malformed checksum is ignored, never trusted");
        assert!(i.files.iter().find(|f| f.path == "README.md").unwrap().sha256.is_none());
        let labels: Vec<&str> = i.presets.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels[0], "GGUF · Q4_0", "smallest quantisation first: {labels:?}");
        assert_eq!(labels[1], "GGUF · Q8_0");
        assert!(labels.contains(&"Safetensors weights + config & tokenizer") && labels.contains(&"All files"));
        assert_eq!(i.presets.last().unwrap().bytes, i.total_bytes);
    }

    #[test]
    fn paging_links_never_leave_the_endpoint() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(reqwest::header::LINK, "<https://huggingface.co/api/models/a/b/tree/main?cursor=1>; rel=\"next\"".parse().unwrap());
        assert!(next_link(&h, "https://huggingface.co").is_some());
        h.insert(reqwest::header::LINK, "<https://evil.example/steal>; rel=\"next\"".parse().unwrap());
        assert!(next_link(&h, "https://huggingface.co").is_none());
        h.insert(reqwest::header::LINK, "<https://huggingface.co.evil.example/x>; rel=\"next\"".parse().unwrap());
        assert!(next_link(&h, "https://huggingface.co").is_none());
    }

    #[test]
    fn token_becomes_a_bearer_header_only_when_given() {
        assert!(auth_headers(None).is_empty() && auth_headers(Some("  ")).is_empty());
        assert_eq!(auth_headers(Some(" hf_x ")), vec![("Authorization".to_string(), "Bearer hf_x".to_string())]);
    }
}
