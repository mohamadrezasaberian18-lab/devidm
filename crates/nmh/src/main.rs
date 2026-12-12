//! Browser native-messaging host. The browser starts this process and talks to it over
//! stdio (4-byte little-endian length + JSON). Each message is forwarded to the running
//! Devidm app over its per-user named pipe together with the local auth token. If the app
//! is not running it is started first.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde_json::{json, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const MAX_MSG: usize = 1024 * 1024;
const APP_ID: &str = "app.devidm.desktop";
/// Commands the extension may send. Everything else is rejected here, before the app.
const ALLOWED: &[&str] = &["ping", "add", "show", "sign_in", "forget_sign_in"];
/// Commands that start the app when it isn't running. Status checks and the shared sign-in (which
/// the extension refreshes in the background) never do.
const LAUNCHES: &[&str] = &["add", "show"];

fn read_msg(r: &mut impl Read) -> io::Result<Option<Value>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let n = u32::from_le_bytes(len) as usize;
    if n > MAX_MSG {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
    }
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf)?;
    serde_json::from_slice(&buf).map(Some).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn write_msg(w: &mut impl Write, v: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(v)?;
    w.write_all(&(bytes.len() as u32).to_le_bytes())?;
    w.write_all(&bytes)?;
    w.flush()
}

fn data_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join(APP_ID))
}

fn pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    let safe: String = user.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!(r"\\.\pipe\devidm-{safe}")
}

fn launch_app() {
    let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) else { return };
    for name in ["Devidm.exe", "devidm-app.exe"] {
        let p = dir.join(name);
        if p.exists() {
            let _ = std::process::Command::new(p).spawn();
            return;
        }
    }
}

fn open_pipe(allow_launch: bool) -> io::Result<std::fs::File> {
    let name = pipe_name();
    let deadline = Instant::now() + Duration::from_secs(if allow_launch { 15 } else { 2 });
    let mut launched = false;
    loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(&name) {
            Ok(f) => return Ok(f),
            Err(e) => {
                // 2 = not found (app not running), 231 = all instances busy
                if e.raw_os_error() == Some(2) && allow_launch && !launched {
                    launch_app();
                    launched = true;
                }
                if Instant::now() > deadline {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn forward(mut msg: Value, token: &str) -> Value {
    let cmd = msg.get("cmd").and_then(Value::as_str).unwrap_or("").to_string();
    if !ALLOWED.contains(&cmd.as_str()) {
        return json!({"ok": false, "error": "unknown command"});
    }
    msg["token"] = json!(token);
    let pipe = match open_pipe(LAUNCHES.contains(&cmd.as_str())) {
        Ok(p) => p,
        Err(_) => return json!({"ok": false, "error": "Devidm is not running"}),
    };
    let mut line = serde_json::to_vec(&msg).unwrap_or_default();
    line.push(b'\n');
    let mut w = &pipe;
    if w.write_all(&line).and_then(|_| w.flush()).is_err() {
        return json!({"ok": false, "error": "could not reach Devidm"});
    }
    let mut resp = String::new();
    if BufReader::new(&pipe).take(MAX_MSG as u64).read_line(&mut resp).is_err() {
        return json!({"ok": false, "error": "no response from Devidm"});
    }
    serde_json::from_str(&resp).unwrap_or_else(|_| json!({"ok": false, "error": "invalid response"}))
}

fn main() {
    let token = data_dir()
        .and_then(|d| std::fs::read_to_string(d.join("ipc.token")).ok())
        .map(|t| t.trim().to_string());
    let stdin = io::stdin();
    let stdout = io::stdout();
    let (mut r, mut w) = (stdin.lock(), stdout.lock());
    loop {
        let msg = match read_msg(&mut r) {
            Ok(Some(m)) => m,
            Ok(None) => return, // browser closed the port
            Err(_) => return,
        };
        let reply = match &token {
            Some(t) => forward(msg, t),
            None => {
                // First run: the app creates the token on startup.
                launch_app();
                std::thread::sleep(Duration::from_secs(3));
                match data_dir().and_then(|d| std::fs::read_to_string(d.join("ipc.token")).ok()) {
                    Some(t) => forward(msg, t.trim()),
                    None => json!({"ok": false, "error": "Devidm has not been started yet"}),
                }
            }
        };
        if write_msg(&mut w, &reply).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_roundtrip() {
        let mut buf = Vec::new();
        write_msg(&mut buf, &json!({"cmd": "ping"})).unwrap();
        let v = read_msg(&mut buf.as_slice()).unwrap().unwrap();
        assert_eq!(v["cmd"], "ping");
    }

    #[test]
    fn rejects_oversized() {
        let mut buf = ((MAX_MSG + 1) as u32).to_le_bytes().to_vec();
        buf.extend_from_slice(b"{}");
        assert!(read_msg(&mut buf.as_slice()).is_err());
    }

    #[test]
    fn rejects_unknown_command() {
        let v = forward(json!({"cmd": "delete_everything"}), "t");
        assert_eq!(v["ok"], false);
        // The control channel (CLI and MCP server) is never reachable from the browser.
        let v = forward(json!({"cmd": "ctl", "op": "settings"}), "t");
        assert_eq!(v["error"], "unknown command");
    }

    #[test]
    fn only_downloads_and_show_start_the_app() {
        assert!(LAUNCHES.iter().all(|c| ALLOWED.contains(c)));
        for quiet in ["ping", "sign_in", "forget_sign_in"] {
            assert!(ALLOWED.contains(&quiet) && !LAUNCHES.contains(&quiet), "{quiet}");
        }
    }
}
