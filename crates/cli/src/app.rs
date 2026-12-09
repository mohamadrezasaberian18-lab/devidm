//! Commands that control the running Devidm app (the same queue and history as the window).

use crate::client::call;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

pub const USAGE: &str = "\
CONTROL THE RUNNING APP (same queue and history as the window):
  devidm list [--status queued|downloading|paused|completed|failed]
  devidm status <ID>
  devidm add <URL>... [-d DIR] [-n NAME] [--sha256 HEX] [-c N] [--paused]
  devidm video <URL> [--inspect] [-q 1080p|4K|...] [--audio mp3|m4a|opus|flac] [--container mp4|mkv|webm]
               [--subs en] [--playlist] [--sponsorblock] [-d DIR] [--paused]
  devidm model <OWNER/NAME or huggingface.co link> [--list] [--preset Q4_K_M] [--file PATH]... [-d DIR]
               token for gated models: HF_TOKEN environment variable (preferred) or --token
  devidm pause <ID> | --all        devidm resume <ID> | --all
  devidm remove <ID> [--delete-file]
  devidm wait <ID> [--timeout SECONDS]     waits; exit code 0 = completed, 1 = failed
  devidm stats | devidm settings
  devidm mcp                               run as a local MCP server on stdin/stdout (for AI assistants)
Add --json to any of these for machine-readable output.";

const BOOL_FLAGS: &[&str] = &["json", "all", "paused", "delete-file", "inspect", "list", "playlist", "sponsorblock"];

struct Opts {
    pos: Vec<String>,
    val: HashMap<String, Vec<String>>,
    flag: HashSet<String>,
}

impl Opts {
    fn parse(args: &[String]) -> Result<Opts, String> {
        let short = |s: &str| match s {
            "d" => "dir", "n" => "name", "c" => "connections", "q" => "quality", _ => "",
        };
        let mut o = Opts { pos: vec![], val: HashMap::new(), flag: HashSet::new() };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if let Some(name) = a.strip_prefix("--").or_else(|| a.strip_prefix('-').filter(|s| s.len() == 1)) {
                let name = if a.starts_with("--") { name } else { short(name) };
                if name.is_empty() {
                    return Err(format!("unknown option {a}"));
                }
                if BOOL_FLAGS.contains(&name) {
                    o.flag.insert(name.to_string());
                } else {
                    let v = it.next().ok_or_else(|| format!("{a} needs a value"))?;
                    o.val.entry(name.to_string()).or_default().push(v.clone());
                }
            } else {
                o.pos.push(a.clone());
            }
        }
        Ok(o)
    }
    fn one(&self, k: &str) -> Option<&str> {
        self.val.get(k).and_then(|v| v.last()).map(String::as_str)
    }
    fn many(&self, k: &str) -> Vec<String> {
        self.val.get(k).cloned().unwrap_or_default()
    }
    fn has(&self, k: &str) -> bool {
        self.flag.contains(k)
    }
}

fn bytes(n: f64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (n, 0);
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{v:.0} B") } else { format!("{v:.1} {}", U[i]) }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn row(t: &Value) -> String {
    let pct = t.get("percent").and_then(Value::as_f64).map(|p| format!("{p:.0}%")).unwrap_or_else(|| "-".into());
    let size = t.get("total").and_then(Value::as_u64).map(|n| bytes(n as f64)).unwrap_or_else(|| "?".into());
    let speed = t.get("speed_bytes_per_sec").and_then(Value::as_u64).filter(|n| *n > 0).map(|n| format!("{}/s", bytes(n as f64))).unwrap_or_default();
    format!("{:>5}  {:<11} {:>5} {:>10} {:>11}  {}", t["id"], s(t, "status"), pct, size, speed, s(t, "name"))
}

fn print(v: &Value, json: bool, human: impl FnOnce(&Value)) {
    if json {
        println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    } else {
        human(v);
    }
}

fn need_id(o: &Opts) -> Result<u64, String> {
    o.pos.first().and_then(|s| s.trim_start_matches('#').parse().ok()).ok_or_else(|| "give the download's ID (see `devidm list`)".to_string())
}

/// Runs an app command. `Ok(exit_code)`.
pub fn run(argv: &[String]) -> Result<i32, String> {
    let cmd = argv[0].as_str();
    let o = Opts::parse(&argv[1..])?;
    let json = o.has("json");
    match cmd {
        "list" => {
            let mut args = json!({});
            if let Some(st) = o.one("status") {
                args["status"] = json!(st);
            }
            let v = call("list", args)?;
            print(&v, json, |v| {
                let tasks = v["tasks"].as_array().cloned().unwrap_or_default();
                if tasks.is_empty() {
                    println!("No downloads.");
                }
                for t in &tasks {
                    println!("{}", row(t));
                }
            });
        }
        "status" => {
            let v = call("get", json!({ "id": need_id(&o)? }))?;
            print(&v, json, |v| {
                println!("{}", row(v));
                for k in ["url", "path", "error"] {
                    if let Some(x) = v.get(k).and_then(Value::as_str) {
                        println!("  {k}: {x}");
                    }
                }
                for n in v["notices"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    println!("  note: {n}");
                }
            });
        }
        "add" => {
            if o.pos.is_empty() {
                return Err("give at least one URL".into());
            }
            let mut out = vec![];
            for url in &o.pos {
                let mut a = json!({ "url": url, "paused": o.has("paused"), "source": "cli" });
                if let Some(d) = o.one("dir") { a["dir"] = json!(d); }
                if let Some(n) = o.one("name") { a["name"] = json!(n); }
                if let Some(h) = o.one("sha256") { a["sha256"] = json!(h); }
                if let Some(c) = o.one("connections") { a["connections"] = json!(c.parse::<u64>().map_err(|_| "connections must be a number")?); }
                out.push(call("add", a)?);
            }
            print(&json!(out), json, |_| {
                for r in &out {
                    let dup = r["duplicate"].as_bool() == Some(true);
                    println!("{} #{}", if dup { "already in the queue:" } else { "added" }, r["id"]);
                }
            });
        }
        "video" => {
            let url = o.pos.first().ok_or("give a video address")?;
            if o.has("inspect") {
                let v = call("media_inspect", json!({ "url": url, "playlist": o.has("playlist") }))?;
                print(&v, json, |v| {
                    println!("{}", s(v, "title"));
                    println!("  {} · {}", s(v, "extractor"), v["duration_secs"].as_u64().map(|d| format!("{d}s")).unwrap_or_default());
                    for p in v["presets"].as_array().into_iter().flatten() {
                        let est = p["estimated_bytes"].as_u64().map(|n| format!("  ~{}", bytes(n as f64))).unwrap_or_default();
                        println!("  {}{est}", s(p, "label"));
                    }
                    if v["drm"].as_bool() == Some(true) {
                        println!("  DRM-protected: Devidm will not download this.");
                    }
                });
            } else {
                let mut a = json!({ "url": url, "playlist": o.has("playlist"), "sponsorblock": o.has("sponsorblock"), "paused": o.has("paused"), "source": "cli" });
                for (k, f) in [("quality", "quality"), ("audio", "audio"), ("container", "container"), ("dir", "dir")] {
                    if let Some(x) = o.one(f) { a[k] = json!(x); }
                }
                if !o.many("subs").is_empty() { a["subtitles"] = json!(o.many("subs")); }
                let v = call("video_add", a)?;
                print(&v, json, |v| println!("{} #{}  {}", if v["duplicate"] == true { "already in the queue:" } else { "added" }, v["id"], s(v, "title")));
            }
        }
        "model" => {
            let repo = o.pos.first().ok_or("give a model, e.g. ggml-org/tiny-llamas")?;
            let token = o.one("token").map(str::to_string).or_else(|| std::env::var("HF_TOKEN").ok()).filter(|t| !t.is_empty());
            if o.has("list") {
                let v = call("hf_inspect", json!({ "repo": repo, "token": token }))?;
                print(&v, json, |v| {
                    println!("{}  ({} files, {})", s(&v["repo"], "id"), v["files"].as_array().map(Vec::len).unwrap_or(0), bytes(v["total_bytes"].as_f64().unwrap_or(0.0)));
                    println!("choices (use --preset):");
                    for p in v["presets"].as_array().into_iter().flatten() {
                        println!("  {:<48} {}", s(p, "label"), bytes(p["bytes"].as_f64().unwrap_or(0.0)));
                    }
                });
            } else {
                let mut a = json!({ "repo": repo, "token": token, "paths": o.many("file") });
                if let Some(p) = o.one("preset") { a["preset"] = json!(p); }
                if let Some(d) = o.one("dir") { a["dir"] = json!(d); }
                let v = call("hf_add", a)?;
                print(&v, json, |v| {
                    println!("queued {} file(s), {}", v["ids"].as_array().map(Vec::len).unwrap_or(0), bytes(v["bytes"].as_f64().unwrap_or(0.0)));
                    for k in v["skipped"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                        println!("  skipped: {k}");
                    }
                });
            }
        }
        "pause" | "resume" => {
            let a = if o.has("all") { json!({ "all": true }) } else { json!({ "id": need_id(&o)? }) };
            let v = call(cmd, a)?;
            print(&v, json, |_| println!("ok"));
        }
        "remove" => {
            let v = call("remove", json!({ "id": need_id(&o)?, "delete_file": o.has("delete-file") }))?;
            print(&v, json, |v| println!("removed #{}{}", v["id"], if v["file_deleted"] == true { " and its file" } else { " (the file was kept)" }));
        }
        "wait" => {
            let id = need_id(&o)?;
            let limit = o.one("timeout").and_then(|t| t.parse::<u64>().ok()).map(Duration::from_secs);
            let start = Instant::now();
            loop {
                let t = call("get", json!({ "id": id }))?;
                match t["status"].as_str().unwrap_or("") {
                    "completed" => {
                        eprintln!();
                        print(&t, json, |t| println!("completed: {}", s(t, "path")));
                        return Ok(0);
                    }
                    "failed" => {
                        eprintln!();
                        print(&t, json, |t| println!("failed: {}", s(t, "error")));
                        return Ok(1);
                    }
                    _ => eprint!("\r{}   ", row(&t)),
                }
                if limit.is_some_and(|l| start.elapsed() > l) {
                    eprintln!();
                    return Err("timed out waiting".into());
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        "stats" | "settings" => {
            let v = call(cmd, json!({}))?;
            print(&v, json, |v| {
                if let Some(m) = v.as_object() {
                    for (k, x) in m {
                        println!("{k:<26} {x}");
                    }
                }
            });
        }
        other => return Err(format!("unknown command '{other}'. Run `devidm --help`.")),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn options_parse() {
        let o = Opts::parse(&v(&["https://a/b", "-d", "D:/x", "--file", "a", "--file", "b", "--json", "--paused", "-q", "1080p"])).unwrap();
        assert_eq!(o.pos, vec!["https://a/b"]);
        assert_eq!(o.one("dir"), Some("D:/x"));
        assert_eq!(o.many("file"), vec!["a", "b"]);
        assert_eq!(o.one("quality"), Some("1080p"));
        assert!(o.has("json") && o.has("paused") && !o.has("all"));
        assert!(Opts::parse(&v(&["--dir"])).is_err(), "a value is required");
        assert!(Opts::parse(&v(&["-z", "1"])).is_err(), "unknown short option");
    }

    #[test]
    fn sizes_and_rows() {
        assert_eq!(bytes(0.0), "0 B");
        assert_eq!(bytes(1536.0), "1.5 KB");
        let t = json!({"id": 7, "status": "downloading", "percent": 42.0, "total": 1048576u64, "speed_bytes_per_sec": 2048u64, "name": "f.zip"});
        let r = row(&t);
        assert!(r.contains("42%") && r.contains("1.0 MB") && r.contains("2.0 KB/s") && r.ends_with("f.zip"), "{r}");
    }
}
