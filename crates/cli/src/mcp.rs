//! `devidm mcp`: a local Model Context Protocol server on stdin/stdout.
//!
//! It is a client of the running app (same queue and history) and is deliberately narrower than
//! the CLI, because the caller is an AI assistant, not the person at the keyboard:
//!
//! * no tool deletes files, changes settings, or reads files;
//! * downloads can only go to the download folder or a validated sub-folder of it;
//! * web addresses must be http(s) and must not point at this computer or a private network
//!   (names are resolved and every address is checked), which keeps an assistant from probing
//!   local services or cloud metadata endpoints through Devidm;
//! * a Hugging Face token is read from the server's own `HF_TOKEN` environment variable and is
//!   never accepted as a tool argument, so it never passes through the model;
//! * everything it queues is labelled `mcp` and shows up in the app like any other download.

use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};

const SERVER_NAME: &str = "devidm";
const SUPPORTED: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_LINE: usize = 1024 * 1024;

pub type Backend<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value, String>;

// ---------------------------------------------------------------------------- address policy

fn ip_blocked(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v4_blocked(v),
        IpAddr::V6(v) => {
            if let Some(m) = v.to_ipv4_mapped() {
                return v4_blocked(m);
            }
            v6_blocked(v)
        }
    }
}

fn v4_blocked(v: Ipv4Addr) -> bool {
    let o = v.octets();
    v.is_loopback()
        || v.is_private()
        || v.is_link_local()
        || v.is_unspecified()
        || v.is_broadcast()
        || v.is_multicast()
        || (o[0] == 100 && (64..128).contains(&o[1])) // carrier-grade NAT
        || o[0] == 0
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF protocol assignments
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmarking
        || o[0] >= 240
}

fn v6_blocked(v: Ipv6Addr) -> bool {
    let s = v.segments();
    v.is_loopback() || v.is_unspecified() || v.is_multicast() || (s[0] & 0xfe00) == 0xfc00 /* unique local */ || (s[0] & 0xffc0) == 0xfe80 /* link local */
}

/// Names that are local by definition, checked before any lookup.
fn name_blocked(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    h == "localhost" || h.ends_with(".localhost") || h.ends_with(".local") || h.ends_with(".internal") || h.ends_with(".lan") || h.ends_with(".home.arpa") || !h.contains('.') && h.parse::<IpAddr>().is_err()
}

/// Checks a URL against the policy using only what is in the text (no lookups).
pub fn check_url_static(raw: &str) -> Result<url::Url, String> {
    let u = url::Url::parse(raw.trim()).map_err(|_| "that is not a valid web address".to_string())?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err("only http:// and https:// addresses are allowed".into());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("addresses with a user name or password are not allowed".into());
    }
    match u.host() {
        None => Err("the address has no host".into()),
        Some(url::Host::Ipv4(a)) if ip_blocked(IpAddr::V4(a)) => Err("addresses on this computer or a private network are not allowed".into()),
        Some(url::Host::Ipv6(a)) if ip_blocked(IpAddr::V6(a)) => Err("addresses on this computer or a private network are not allowed".into()),
        Some(url::Host::Domain(d)) if name_blocked(d) => Err("addresses on this computer or a private network are not allowed".into()),
        Some(_) => Ok(u),
    }
}

/// Static check, then resolves the host and rejects it if ANY address is local or private.
pub fn check_url(raw: &str) -> Result<String, String> {
    let u = check_url_static(raw)?;
    if let Some(url::Host::Domain(d)) = u.host() {
        let port = u.port_or_known_default().unwrap_or(443);
        if let Ok(addrs) = (d, port).to_socket_addrs() {
            if addrs.into_iter().any(|a| ip_blocked(a.ip())) {
                return Err("that host resolves to this computer or a private network, which is not allowed".into());
            }
        }
    }
    Ok(u.to_string())
}

/// A relative sub-folder of the download folder: no drive, no `..`, no odd characters.
pub fn check_subfolder(s: &str) -> Result<String, String> {
    let s = s.trim().replace('\\', "/");
    let ok = !s.is_empty()
        && s.len() <= 200
        && !s.starts_with('/')
        && s.split('/').all(|c| !c.is_empty() && c != "." && c != ".." && !c.contains(':') && !c.ends_with(['.', ' ']) && c.chars().all(|ch| !ch.is_control() && !"<>\"|?*".contains(ch)));
    if ok { Ok(s) } else { Err("subfolder must be a plain relative folder name such as 'Models/llama'".into()) }
}

fn check_filename(s: &str) -> Result<String, String> {
    let s = s.trim();
    if s.is_empty() || s.len() > 200 || s.contains(['/', '\\', ':', '\0']) || s == "." || s == ".." {
        return Err("filename must be a plain file name without folders".into());
    }
    Ok(s.to_string())
}

// ---------------------------------------------------------------------------- tools

fn tools() -> Value {
    let ro = json!({ "readOnlyHint": true, "openWorldHint": false });
    let net = json!({ "readOnlyHint": true, "openWorldHint": true });
    let add = json!({ "readOnlyHint": false, "destructiveHint": false, "openWorldHint": true });
    let id = json!({ "type": "object", "properties": { "id": { "type": "integer", "description": "Download id from list_downloads" } }, "required": ["id"] });
    json!([
        { "name": "list_downloads", "description": "List downloads in Devidm with status, progress and speed.",
          "inputSchema": { "type": "object", "properties": { "status": { "type": "string", "enum": ["queued", "downloading", "paused", "completed", "failed"] } } }, "annotations": ro },
        { "name": "get_download", "description": "Details of one download, including any error and notices.", "inputSchema": id, "annotations": ro },
        { "name": "get_stats", "description": "Counts of downloads by status and the current total speed.", "inputSchema": { "type": "object", "properties": {} }, "annotations": ro },
        { "name": "add_download", "description": "Queue a file download (http or https, public addresses only). Saved in Devidm's download folder, optionally in a subfolder.",
          "inputSchema": { "type": "object", "properties": {
              "url": { "type": "string" },
              "subfolder": { "type": "string", "description": "Relative folder inside the download folder, e.g. 'Work/reports'" },
              "filename": { "type": "string" },
              "sha256": { "type": "string", "description": "Expected SHA-256; the download fails if the file does not match" },
              "paused": { "type": "boolean" } }, "required": ["url"] }, "annotations": add },
        { "name": "inspect_video", "description": "Look up what a video page offers (title, duration, qualities) without downloading. Needs the video tools installed in Devidm.",
          "inputSchema": { "type": "object", "properties": { "url": { "type": "string" } }, "required": ["url"] }, "annotations": net },
        { "name": "download_video", "description": "Queue a video or audio download. DRM-protected video is refused.",
          "inputSchema": { "type": "object", "properties": {
              "url": { "type": "string" },
              "quality": { "type": "string", "description": "A quality label from inspect_video, e.g. '1080p' or '4K'. Default: best." },
              "audio_only": { "type": "string", "enum": ["mp3", "m4a", "opus", "flac", "wav", "aac"] },
              "container": { "type": "string", "enum": ["mp4", "mkv", "webm"] },
              "subfolder": { "type": "string" } }, "required": ["url"] }, "annotations": add },
        { "name": "inspect_model", "description": "List a Hugging Face model repository's files and the download choices (e.g. each GGUF quantisation with its size).",
          "inputSchema": { "type": "object", "properties": { "repo": { "type": "string", "description": "owner/name or a huggingface.co link" } }, "required": ["repo"] }, "annotations": net },
        { "name": "download_model", "description": "Queue files of a Hugging Face model. Choose with `preset` (a choice label from inspect_model, e.g. 'Q4_K_M') or `files`. Large files are checksum-verified.",
          "inputSchema": { "type": "object", "properties": {
              "repo": { "type": "string" },
              "preset": { "type": "string" },
              "files": { "type": "array", "items": { "type": "string" } },
              "subfolder": { "type": "string", "description": "Relative folder inside the download folder. Default: Models" } }, "required": ["repo"] }, "annotations": add },
        { "name": "pause_download", "description": "Pause a download (progress is kept).", "inputSchema": id, "annotations": { "readOnlyHint": false, "destructiveHint": false } },
        { "name": "resume_download", "description": "Resume a paused or failed download.", "inputSchema": id, "annotations": { "readOnlyHint": false, "destructiveHint": false } },
        { "name": "remove_download", "description": "Remove a download from Devidm's list. Never deletes the downloaded file.", "inputSchema": id, "annotations": { "readOnlyHint": false, "destructiveHint": false } }
    ])
}

fn s_arg<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

/// Resolves `subfolder` against the app's download folder.
fn dir_for(be: Backend, sub: Option<&str>) -> Result<Option<String>, String> {
    let Some(sub) = sub else { return Ok(None) };
    let sub = check_subfolder(sub)?;
    let st = be("settings", json!({}))?;
    let base = st.get("download_dir").and_then(Value::as_str).ok_or("could not read the download folder")?;
    let joined = format!("{}/{}", base.trim_end_matches(['/', '\\']), sub);
    Ok(Some(if cfg!(windows) { joined.replace('/', "\\") } else { joined }))
}

fn call_tool(name: &str, a: &Value, be: Backend) -> Result<Value, String> {
    let id = || a.get("id").and_then(Value::as_u64).ok_or_else(|| "id is required".to_string());
    match name {
        "list_downloads" => {
            let mut args = json!({});
            if let Some(st) = s_arg(a, "status") {
                args["status"] = json!(st);
            }
            be("list", args)
        }
        "get_download" => be("get", json!({ "id": id()? })),
        "get_stats" => be("stats", json!({})),
        "add_download" => {
            let url = check_url(s_arg(a, "url").ok_or("url is required")?)?;
            let mut args = json!({ "url": url, "paused": a.get("paused").and_then(Value::as_bool).unwrap_or(false), "source": "mcp" });
            if let Some(d) = dir_for(be, s_arg(a, "subfolder"))? { args["dir"] = json!(d); }
            if let Some(n) = s_arg(a, "filename") { args["name"] = json!(check_filename(n)?); }
            if let Some(h) = s_arg(a, "sha256") {
                if h.len() != 64 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err("sha256 must be 64 hexadecimal characters".into());
                }
                args["sha256"] = json!(h);
            }
            be("add", args)
        }
        "inspect_video" => be("media_inspect", json!({ "url": check_url(s_arg(a, "url").ok_or("url is required")?)?, "playlist": false, "source": "mcp" })),
        "download_video" => {
            let url = check_url(s_arg(a, "url").ok_or("url is required")?)?;
            let mut args = json!({ "url": url, "source": "mcp" });
            for k in ["quality", "container"] {
                if let Some(v) = s_arg(a, k) { args[k] = json!(v); }
            }
            if let Some(v) = s_arg(a, "audio_only") { args["audio"] = json!(v); }
            if let Some(d) = dir_for(be, s_arg(a, "subfolder"))? { args["dir"] = json!(d); }
            be("video_add", args)
        }
        "inspect_model" => be("hf_inspect", json!({ "repo": s_arg(a, "repo").ok_or("repo is required")?, "token": std::env::var("HF_TOKEN").ok() })),
        "download_model" => {
            let repo = s_arg(a, "repo").ok_or("repo is required")?;
            let files: Vec<String> = a.get("files").and_then(Value::as_array).map(|v| v.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
            let mut args = json!({ "repo": repo, "paths": files, "token": std::env::var("HF_TOKEN").ok() });
            if let Some(p) = s_arg(a, "preset") { args["preset"] = json!(p); }
            if let Some(d) = dir_for(be, s_arg(a, "subfolder"))? { args["dir"] = json!(d); }
            be("hf_add", args)
        }
        "pause_download" => be("pause", json!({ "id": id()? })),
        "resume_download" => be("resume", json!({ "id": id()? })),
        "remove_download" => be("remove", json!({ "id": id()?, "delete_file": false })),
        other => Err(format!("unknown tool '{other}'")),
    }
}

// ---------------------------------------------------------------------------- protocol

fn reply(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: &Value, code: i64, msg: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": msg } })
}

/// Handles one JSON-RPC message. Returns the reply, or `None` for notifications.
pub fn handle(msg: &Value, be: Backend) -> Option<Value> {
    let method = msg.get("method").and_then(Value::as_str)?;
    let id = msg.get("id")?; // no id = notification: never answered
    Some(match method {
        "initialize" => {
            let asked = msg.pointer("/params/protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = if SUPPORTED.contains(&asked) { asked } else { SUPPORTED[0] };
            reply(id, json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
                "instructions": "Controls the user's Devidm download manager. The Devidm app must be running. Downloads go to the user's download folder; this server cannot delete files or change settings."
            }))
        }
        "ping" => reply(id, json!({})),
        "tools/list" => reply(id, json!({ "tools": tools() })),
        "tools/call" => {
            let name = msg.pointer("/params/name").and_then(Value::as_str).unwrap_or("");
            let args = msg.pointer("/params/arguments").cloned().unwrap_or_else(|| json!({}));
            if !tools().as_array().unwrap().iter().any(|t| t["name"] == name) {
                return Some(rpc_error(id, -32602, &format!("unknown tool '{name}'")));
            }
            match call_tool(name, &args, be) {
                Ok(v) => reply(id, json!({ "content": [{ "type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default() }], "isError": false })),
                // Tool failures are results, not protocol errors, so the assistant can read and react.
                Err(e) => reply(id, json!({ "content": [{ "type": "text", "text": e }], "isError": true })),
            }
        }
        _ => rpc_error(id, -32601, "method not found"),
    })
}

pub fn serve_stdio() {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    let mut be = |op: &str, args: Value| crate::client::call(op, args);
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let resp = if line.len() > MAX_LINE {
            Some(rpc_error(&Value::Null, -32600, "message too large"))
        } else {
            match serde_json::from_str::<Value>(&line) {
                Ok(v) if v.is_array() => Some(rpc_error(&Value::Null, -32600, "batches are not supported")),
                Ok(v) => handle(&v, &mut be),
                Err(_) => Some(rpc_error(&Value::Null, -32700, "parse error")),
            }
        };
        if let Some(r) = resp {
            let _ = writeln!(out, "{}", serde_json::to_string(&r).unwrap_or_default());
            let _ = out.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(msg: Value, calls: &mut Vec<(String, Value)>) -> Option<Value> {
        let mut be = |op: &str, a: Value| -> Result<Value, String> {
            calls.push((op.to_string(), a));
            if op == "settings" {
                return Ok(json!({ "download_dir": "C:\\Users\\u\\Downloads\\Devidm" }));
            }
            Ok(json!({ "ok": true }))
        };
        handle(&msg, &mut be)
    }

    fn tool(name: &str, args: Value) -> (Value, Vec<(String, Value)>) {
        let mut calls = vec![];
        let r = run(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}), &mut calls).unwrap();
        (r, calls)
    }

    fn is_error(r: &Value) -> bool {
        r["result"]["isError"] == true
    }

    #[test]
    fn handshake_and_tool_list() {
        let mut c = vec![];
        let r = run(json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}), &mut c).unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "devidm");
        let r = run(json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}), &mut c).unwrap();
        assert_eq!(r["result"]["protocolVersion"], SUPPORTED[0], "unknown versions get our newest");
        assert!(run(json!({"jsonrpc":"2.0","method":"notifications/initialized"}), &mut c).is_none(), "notifications get no reply");
        let r = run(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}), &mut c).unwrap();
        let names: Vec<&str> = r["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        for n in ["list_downloads", "add_download", "download_model", "download_video", "remove_download"] {
            assert!(names.contains(&n), "{n}");
        }
        assert!(!names.iter().any(|n| n.contains("delete") || n.contains("setting") || n.contains("shell") || n.contains("file")), "{names:?}");
        let r = run(json!({"jsonrpc":"2.0","id":3,"method":"nope"}), &mut c).unwrap();
        assert_eq!(r["error"]["code"], -32601);
        assert_eq!(run(json!({"jsonrpc":"2.0","id":4,"method":"ping"}), &mut c).unwrap()["result"], json!({}));
    }

    #[test]
    fn private_and_local_addresses_are_refused() {
        for bad in [
            "http://localhost/x", "http://127.0.0.1:8080/x", "http://[::1]/x", "http://10.1.2.3/x", "http://192.168.0.1/",
            "http://172.16.5.5/", "http://169.254.169.254/latest/meta-data", "http://0.0.0.0/", "http://100.64.1.1/",
            "http://[::ffff:127.0.0.1]/", "http://[fd00::1]/", "http://[fe80::1]/", "http://printer.local/", "http://intranet/", "http://svc.internal/",
            "http://user:pw@example.com/", "file:///c:/windows/win.ini", "ftp://example.com/x", "javascript:alert(1)", "not a url",
            "http://2130706433/", "http://0x7f.0.0.1/", "http://127.1/",
        ] {
            assert!(check_url_static(bad).is_err(), "{bad} must be refused");
        }
        for good in ["https://example.com/a.zip", "http://203.0.113.9/x", "https://huggingface.co/a/b", "https://[2606:4700::1111]/"] {
            assert!(check_url_static(good).is_ok(), "{good} must be allowed");
        }
    }

    #[test]
    fn subfolders_cannot_escape() {
        for bad in ["..", "../x", "a/../../b", "/abs", "C:/x", "C:\\x", "a//b", "", "a/./b", "con:", "a/b.", "x|y", "a\0b"] {
            assert!(check_subfolder(bad).is_err(), "{bad:?}");
        }
        assert_eq!(check_subfolder("Work\\reports").unwrap(), "Work/reports");
    }

    #[test]
    fn downloads_are_confined_and_labelled() {
        let (r, calls) = tool("add_download", json!({"url": "https://example.com/a.zip", "subfolder": "Work/x", "filename": "a.zip"}));
        assert!(!is_error(&r), "{r}");
        let add = calls.iter().find(|(o, _)| o == "add").unwrap();
        assert_eq!(add.1["source"], "mcp");
        let want = if cfg!(windows) { "C:\\Users\\u\\Downloads\\Devidm\\Work\\x" } else { "C:\\Users\\u\\Downloads\\Devidm/Work/x" };
        assert_eq!(add.1["dir"], want);
        // Refusals never reach the app.
        for args in [json!({"url": "http://127.0.0.1/x"}), json!({"url": "https://e.com/a", "subfolder": "../.."}), json!({"url": "https://e.com/a", "filename": "..\\x.exe"}), json!({"url": "https://e.com/a", "sha256": "xyz"}), json!({})] {
            let (r, calls) = tool("add_download", args.clone());
            assert!(is_error(&r), "{args}");
            assert!(calls.iter().all(|(o, _)| o != "add"), "{args} reached the app");
        }
    }

    /// The app never uses the user's video sign-in for requests labelled "mcp".
    #[test]
    fn video_requests_are_labelled_so_they_never_use_the_sign_in() {
        let (_, calls) = tool("inspect_video", json!({"url": "https://example.com/v"}));
        let ins = calls.iter().find(|(o, _)| o == "media_inspect").unwrap();
        assert_eq!(ins.1["source"], "mcp");
        let (_, calls) = tool("download_video", json!({"url": "https://example.com/v"}));
        let add = calls.iter().find(|(o, _)| o == "video_add").unwrap();
        assert_eq!(add.1["source"], "mcp");
    }

    #[test]
    fn removal_never_deletes_files_and_tokens_are_not_arguments() {
        let (_, calls) = tool("remove_download", json!({"id": 5, "delete_file": true}));
        let rm = calls.iter().find(|(o, _)| o == "remove").unwrap();
        assert_eq!(rm.1["delete_file"], false, "the assistant's delete_file is ignored");
        let schema = tools().to_string();
        assert!(!schema.contains("token"), "no tool takes a token");
        let (_, calls) = tool("download_model", json!({"repo": "a/b", "preset": "Q4_K_M", "token": "hf_leak", "subfolder": "Models/x"}));
        let m = calls.iter().find(|(o, _)| o == "hf_add").unwrap();
        assert_ne!(m.1["token"], "hf_leak", "a token supplied by the model is ignored");
    }

    #[test]
    fn unknown_tools_and_bad_ids() {
        let mut c = vec![];
        let r = run(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"rm_rf","arguments":{}}}), &mut c).unwrap();
        assert_eq!(r["error"]["code"], -32602);
        let (r, _) = tool("pause_download", json!({"id": "five"}));
        assert!(is_error(&r));
    }
}
