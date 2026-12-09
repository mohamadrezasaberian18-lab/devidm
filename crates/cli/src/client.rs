//! Talks to the running Devidm app over its per-user named pipe, with the local auth token.
//! No network port is involved; the pipe rejects remote clients.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const APP_ID: &str = "app.devidm.desktop";
const MAX_REPLY: u64 = 64 * 1024 * 1024;

fn data_dir() -> Option<PathBuf> {
    match std::env::var_os("DEVIDM_DATA_DIR") {
        Some(d) if !d.is_empty() => Some(PathBuf::from(d)),
        _ => std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join(APP_ID)),
    }
}

fn pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    let safe: String = user.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!(r"\\.\pipe\devidm-{safe}")
}

fn open_pipe() -> std::io::Result<std::fs::File> {
    let name = pipe_name();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(&name) {
            Ok(f) => return Ok(f),
            // 231 = every pipe instance is busy for a moment: retry briefly.
            Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e),
        }
    }
}

/// Sends one control operation and returns its data, or a sentence for the user.
pub fn call(op: &str, args: Value) -> Result<Value, String> {
    let token = data_dir()
        .and_then(|d| std::fs::read_to_string(d.join("ipc.token")).ok())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .ok_or("Devidm has not been started on this account yet (no access token found). Open Devidm once, then try again.")?;
    let pipe = open_pipe().map_err(|e| {
        if e.raw_os_error() == Some(2) {
            "Devidm is not running. Start the app first.".to_string()
        } else {
            format!("could not reach Devidm: {e}")
        }
    })?;
    let mut line = serde_json::to_vec(&json!({ "token": token, "cmd": "ctl", "op": op, "args": args })).map_err(|e| e.to_string())?;
    line.push(b'\n');
    let mut w = &pipe;
    w.write_all(&line).and_then(|_| w.flush()).map_err(|e| format!("could not send to Devidm: {e}"))?;
    let mut reply = String::new();
    BufReader::new(&pipe).take(MAX_REPLY).read_line(&mut reply).map_err(|e| format!("no answer from Devidm: {e}"))?;
    let v: Value = serde_json::from_str(&reply).map_err(|_| "Devidm sent an unreadable answer (is it an older version?)".to_string())?;
    if v.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    } else {
        Err(v.get("error").and_then(Value::as_str).unwrap_or("unknown error").to_string())
    }
}
