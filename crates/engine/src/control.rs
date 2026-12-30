//! Remote-control operations shared by the CLI and the MCP server.
//!
//! The app exposes these over its authenticated local pipe; this module is the single place that
//! turns an operation name plus JSON arguments into manager calls and a JSON answer, so the
//! behaviour is the same for every client and can be tested without a window.

use crate::manager::{AddRequest, GroupTarget, Manager, TaskAction, TaskStatus, TaskView};
use crate::media::MediaSpec;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;

fn status_name(s: TaskStatus) -> &'static str {
    match s {
        TaskStatus::Queued => "queued",
        TaskStatus::Downloading => "downloading",
        TaskStatus::Paused => "paused",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
    }
}

/// Compact description of a task for scripts and agents.
pub fn summary(t: &TaskView) -> Value {
    let percent = match t.total {
        Some(total) if total > 0 => Some(((t.downloaded as f64 / total as f64) * 1000.0).round() / 10.0),
        _ => None,
    };
    json!({
        "id": t.id,
        "group": t.group,
        "name": t.name,
        "status": status_name(t.status),
        "percent": percent,
        "downloaded": t.downloaded,
        "total": t.total,
        "speed_bytes_per_sec": t.speed,
        "eta_secs": t.eta_secs,
        "category": t.category,
        "host": t.host,
        "url": t.url,
        "path": t.path,
        "error": t.error,
        "checksum_verified": t.checksum_verified,
        "video": t.media,
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct AddArgs {
    url: String,
    dir: Option<PathBuf>,
    name: Option<String>,
    sha256: Option<String>,
    connections: Option<usize>,
    paused: bool,
    media: Option<MediaSpec>,
    source: Option<String>,
}

impl AddArgs {
    fn request(self) -> AddRequest {
        AddRequest {
            url: self.url,
            dir: self.dir,
            file_name: self.name,
            expected_sha256: self.sha256,
            connections: self.connections,
            start_paused: self.paused,
            media: self.media,
            source: Some(self.source.unwrap_or_else(|| "cli".into())),
            ..Default::default()
        }
    }
}

#[derive(Deserialize)]
struct BatchArgs {
    requests: Vec<AddArgs>,
    group: Option<GroupTarget>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct HfArgs {
    repo: String,
    paths: Vec<String>,
    /// A choice from `hf_inspect`, matched by label (case-insensitive substring), e.g. "Q4_K_M".
    preset: Option<String>,
    token: Option<String>,
    dir: Option<PathBuf>,
}

fn args_of<T: for<'de> Deserialize<'de>>(args: &Value) -> Result<T, String> {
    serde_json::from_value(args.clone()).map_err(|e| format!("invalid arguments: {e}"))
}

fn id_of(args: &Value) -> Result<u64, String> {
    args.get("id").and_then(Value::as_u64).ok_or_else(|| "missing task id".to_string())
}

/// Runs one operation. Errors are plain sentences meant to be shown to a person.
pub async fn handle(m: &Manager, op: &str, args: &Value) -> Result<Value, String> {
    match op {
        "list" => {
            let want = args.get("status").and_then(Value::as_str);
            let group = args.get("group_id").and_then(Value::as_u64);
            let rows: Vec<Value> = m
                .list()
                .iter()
                .filter(|t| want.is_none_or(|w| status_name(t.status) == w))
                .filter(|t| group.is_none_or(|id| t.group.as_ref().is_some_and(|g| g.id == id)))
                .map(summary)
                .collect();
            Ok(json!({ "tasks": rows }))
        }
        "get" => {
            let id = id_of(args)?;
            let d = m.detail(id).ok_or_else(|| format!("no download with id {id}"))?;
            let mut v = summary(&d.task);
            v["connections"] = json!(d.task.connections);
            v["retries"] = json!(d.task.retries);
            v["notices"] = json!(d.notices);
            v["resumable"] = json!(d.task.resumable);
            Ok(v)
        }
        "add" | "add_batch" => {
            let input = if op == "add" {
                let single: AddArgs = args_of(args)?;
                if single.url.trim().is_empty() {
                    return Err("missing url".into());
                }
                BatchArgs { requests: vec![single], group: None }
            } else {
                args_of(args)?
            };
            let count = input.requests.len();
            let requests = input.requests.into_iter().map(AddArgs::request).collect();
            let result = m.add_batch(requests, input.group).map_err(|e| e.to_string())?;
            // Return one entry per input, preserving CLI order even when duplicates are interleaved.
            let mut ids = result.ids.into_iter();
            let mut skipped = result.skipped_indices.into_iter().zip(result.skipped).peekable();
            let mut entries = Vec::with_capacity(count);
            for index in 0..count {
                if let Some((_, id)) = skipped.next_if(|(i, _)| *i == index) {
                    entries.push(json!({ "id": id, "duplicate": true, "task": m.task(id).as_ref().map(summary) }));
                } else {
                    let mut entry = json!({ "id": ids.next(), "duplicate": false });
                    if let Some(group) = &result.group {
                        entry["group"] = json!(group);
                    }
                    entries.push(entry);
                }
            }
            if op == "add" {
                Ok(entries.remove(0))
            } else {
                Ok(Value::Array(entries))
            }
        }
        "pause" | "resume" => {
            let all = args.get("all").and_then(Value::as_bool).unwrap_or(false);
            if let Some(group_id) = args.get("group_id") {
                if all || args.get("id").is_some() {
                    return Err("choose one group, one task or all downloads".into());
                }
                let group_id = group_id.as_u64().ok_or("invalid group ID")?;
                let ids: Vec<_> = m
                    .list()
                    .into_iter()
                    .filter(|t| t.group.as_ref().is_some_and(|g| g.id == group_id))
                    .map(|t| t.id)
                    .collect();
                if ids.is_empty() {
                    return Err(format!("no group with id {group_id}"));
                }
                m.manage_tasks(&ids, if op == "pause" { TaskAction::Pause } else { TaskAction::Resume });
                return Ok(json!({ "group_id": group_id, "ids": ids }));
            }
            if all {
                if op == "pause" {
                    m.pause_all()
                } else {
                    m.resume_all()
                }
                return Ok(json!({ "all": true }));
            }
            let id = id_of(args)?;
            if m.detail(id).is_none() {
                return Err(format!("no download with id {id}"));
            }
            if op == "pause" {
                m.pause(id)
            } else {
                m.resume(id)
            }
            Ok(json!({ "id": id }))
        }
        "remove" => {
            let id = id_of(args)?;
            if m.detail(id).is_none() {
                return Err(format!("no download with id {id}"));
            }
            let delete_file = args.get("delete_file").and_then(Value::as_bool).unwrap_or(false);
            m.remove(id, delete_file);
            Ok(json!({ "id": id, "file_deleted": delete_file }))
        }
        "stats" => {
            let tasks = m.list();
            let count = |s: TaskStatus| tasks.iter().filter(|t| t.status == s).count();
            Ok(json!({
                "total": tasks.len(),
                "downloading": count(TaskStatus::Downloading),
                "queued": count(TaskStatus::Queued),
                "paused": count(TaskStatus::Paused),
                "completed": count(TaskStatus::Completed),
                "failed": count(TaskStatus::Failed),
                "speed_bytes_per_sec": tasks.iter().map(|t| t.speed).sum::<u64>(),
                "completed_bytes": tasks.iter().filter(|t| t.status == TaskStatus::Completed).map(|t| t.total.unwrap_or(t.downloaded)).sum::<u64>(),
            }))
        }
        "settings" => {
            let s = m.settings();
            Ok(json!({
                "download_dir": s.download_dir,
                "organize_by_category": s.organize_by_category,
                "max_concurrent": s.max_concurrent,
                "connections_per_download": s.connections_per_download,
                "speed_limit_kbps": s.speed_limit_kbps,
            }))
        }
        "tools_status" => {
            let t = m.media_tools();
            Ok(json!({ "yt_dlp": t.yt_dlp.is_some(), "ffmpeg": t.ffmpeg.is_some() }))
        }
        "media_inspect" => {
            let url = args.get("url").and_then(Value::as_str).ok_or("missing url")?;
            let playlist = args.get("playlist").and_then(Value::as_bool).unwrap_or(false);
            let source = args.get("source").and_then(Value::as_str).unwrap_or("cli");
            let info = m.media_inspect(url, playlist, Some(source)).await.map_err(|e| e.to_string())?;
            serde_json::to_value(info).map_err(|e| e.to_string())
        }
        "video_add" => {
            let url = args.get("url").and_then(Value::as_str).ok_or("missing url")?.to_string();
            if let Some(existing) = m.find_duplicate(&url) {
                return Ok(json!({ "id": existing.id, "duplicate": true, "task": summary(&existing) }));
            }
            let playlist = args.get("playlist").and_then(Value::as_bool).unwrap_or(false);
            let source = args.get("source").and_then(Value::as_str).unwrap_or("cli").to_string();
            let info = m.media_inspect(&url, playlist, Some(&source)).await.map_err(|e| e.to_string())?;
            if info.drm {
                return Err(crate::EngineError::Drm.to_string());
            }
            // Quality: a label such as "1080p" or "4K" (substring, case-insensitive); default best.
            let quality = args.get("quality").and_then(Value::as_str).filter(|q| !q.trim().is_empty());
            let audio = args.get("audio").and_then(Value::as_str).filter(|a| !a.trim().is_empty());
            let mut spec = MediaSpec { embed_metadata: true, playlist, ..Default::default() };
            if let Some(a) = audio {
                spec.audio_only = Some(a.to_ascii_lowercase());
            } else if let Some(q) = quality {
                let q = q.to_ascii_lowercase();
                let hit = info
                    .presets
                    .iter()
                    .filter(|p| p.audio_only.is_none())
                    .find(|p| p.label.to_ascii_lowercase().contains(&q));
                match hit {
                    Some(p) => {
                        spec.format = p.format.clone();
                        spec.estimated_bytes = p.estimated_bytes;
                    }
                    None => {
                        let labels: Vec<&str> =
                            info.presets.iter().filter(|p| p.audio_only.is_none()).map(|p| p.label.as_str()).collect();
                        return Err(format!("this video has no '{q}' quality. Available: {}", labels.join(", ")));
                    }
                }
            }
            spec.container =
                args.get("container").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_string);
            spec.sponsorblock = args.get("sponsorblock").and_then(Value::as_bool).unwrap_or(false);
            if let Some(s) = args.get("subtitles").and_then(Value::as_array) {
                spec.subtitles = s.iter().filter_map(Value::as_str).map(str::to_string).collect();
                spec.embed_subtitles = !spec.subtitles.is_empty();
            }
            let id = m
                .add(AddRequest {
                    url,
                    dir: args.get("dir").and_then(Value::as_str).filter(|d| !d.is_empty()).map(PathBuf::from),
                    start_paused: args.get("paused").and_then(Value::as_bool).unwrap_or(false),
                    media: Some(spec),
                    source: Some(source),
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?;
            Ok(json!({ "id": id, "duplicate": false, "title": info.title }))
        }
        "hf_inspect" => {
            let a: HfArgs = args_of(args)?;
            let ins = m.hf_inspect(&a.repo, a.token.as_deref()).await.map_err(|e| e.to_string())?;
            serde_json::to_value(ins).map_err(|e| e.to_string())
        }
        "hf_add" => {
            let a: HfArgs = args_of(args)?;
            let mut paths = a.paths.clone();
            if let Some(p) = a.preset.as_deref().filter(|p| !p.trim().is_empty()) {
                let ins = m.hf_inspect(&a.repo, a.token.as_deref()).await.map_err(|e| e.to_string())?;
                let needle = p.to_ascii_lowercase();
                let hit = ins.presets.iter().find(|x| x.label.to_ascii_lowercase().contains(&needle));
                match hit {
                    Some(x) => paths.extend(x.paths.iter().cloned()),
                    None => {
                        let labels: Vec<&str> = ins.presets.iter().map(|x| x.label.as_str()).collect();
                        return Err(format!("no choice matches '{p}'. Available: {}", labels.join("; ")));
                    }
                }
            }
            if paths.is_empty() {
                return Err("choose files with `paths` or a `preset`".into());
            }
            let r = m.hf_add(&a.repo, &paths, a.token.as_deref(), a.dir).await.map_err(|e| e.to_string())?;
            serde_json::to_value(r).map_err(|e| e.to_string())
        }
        other => Err(format!("unknown operation '{other}'")),
    }
}
