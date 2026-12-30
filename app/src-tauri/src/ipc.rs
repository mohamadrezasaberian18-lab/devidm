//! Local IPC used by the browser native-messaging host (devidm-nmh).
//!
//! Transport: a per-user Windows named pipe that rejects remote clients and is created with
//! `first_pipe_instance` so another process cannot squat the name. Every request must also
//! carry the random token stored in the user's app-data folder. No TCP port is ever opened.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub static LAST_BROWSER_CONTACT: AtomicU64 = AtomicU64::new(0);

pub fn pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    let safe: String = user.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!(r"\\.\pipe\devidm-{safe}")
}

#[derive(Debug, Deserialize)]
pub struct IpcRequest {
    pub token: String,
    pub cmd: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub referrer: Option<String>,
    #[serde(default)]
    pub cookies: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub browser: Option<String>,
    /// For `cmd: "ctl"`: the control operation and its arguments (see `devidm_engine::control`).
    #[serde(default)]
    pub op: Option<String>,
    #[serde(default)]
    pub args: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub struct IpcResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    pub version: &'static str,
}

impl IpcResponse {
    pub fn ok(id: Option<u64>) -> Self {
        Self { ok: true, error: None, id, data: None, version: env!("CARGO_PKG_VERSION") }
    }
    pub fn data(v: serde_json::Value) -> Self {
        Self { ok: true, error: None, id: None, data: Some(v), version: env!("CARGO_PKG_VERSION") }
    }
    pub fn err(e: impl Into<String>) -> Self {
        Self { ok: false, error: Some(e.into()), id: None, data: None, version: env!("CARGO_PKG_VERSION") }
    }
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Browser link groups always go through the desktop review dialog. They can supply
/// only absolute web addresses, never request headers, paths or queue operations.
pub fn review_links(urls: &[String]) -> Result<String, &'static str> {
    if urls.is_empty() || urls.iter().any(|u| {
        u.chars().any(|c| c.is_whitespace() || c.is_control()) ||
            !url::Url::parse(u).is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
    }) {
        return Err("Select one or more HTTP or HTTPS links.");
    }
    Ok(urls.join("\n"))
}

pub fn touch_contact() {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    LAST_BROWSER_CONTACT.store(now, Ordering::Relaxed);
}

#[cfg(windows)]
pub async fn serve<F, Fut>(token: String, handler: F)
where
    F: Fn(IpcRequest) -> Fut + Send + Sync + Clone + 'static,
    Fut: std::future::Future<Output = IpcResponse> + Send + 'static,
{
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::ServerOptions;

    let name = pipe_name();
    let mut server = match ServerOptions::new().first_pipe_instance(true).reject_remote_clients(true).create(&name) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("devidm: IPC pipe unavailable ({e}); browser integration disabled");
            return;
        }
    };
    loop {
        if server.connect().await.is_err() {
            continue;
        }
        let conn = server;
        server = match ServerOptions::new().reject_remote_clients(true).create(&name) {
            Ok(s) => s,
            Err(_) => return,
        };
        let (token, handler) = (token.clone(), handler.clone());
        tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(conn);
            let mut line = String::new();
            // Bound the request size; a single line of JSON.
            let mut reader = BufReader::new(r.take(256 * 1024));
            if reader.read_line(&mut line).await.is_err() {
                return;
            }
            let resp = match serde_json::from_str::<IpcRequest>(&line) {
                Ok(req) if constant_time_eq(req.token.as_bytes(), token.as_bytes()) => {
                    touch_contact();
                    handler(req).await
                }
                Ok(_) => IpcResponse::err("unauthorized"),
                Err(e) => IpcResponse::err(format!("bad request: {e}")),
            };
            let mut out = serde_json::to_vec(&resp).unwrap_or_default();
            out.push(b'\n');
            let _ = w.write_all(&out).await;
            let _ = w.flush().await;
        });
    }
}

#[cfg(not(windows))]
pub async fn serve<F, Fut>(_token: String, _handler: F)
where
    F: Fn(IpcRequest) -> Fut + Send + Sync + Clone + 'static,
    Fut: std::future::Future<Output = IpcResponse> + Send + 'static,
{
    // TODO(macOS/Linux): Unix domain socket in $XDG_RUNTIME_DIR with 0600 permissions.
}

#[cfg(test)]
mod tests {
    use super::review_links;

    #[test]
    fn review_requires_one_web_address_per_entry() {
        assert!(review_links(&[]).is_err());
        assert!(review_links(&["file:///tmp/x".into()]).is_err());
        assert!(review_links(&["https://example.test/1\nhttps://example.test/2".into()]).is_err());
        let signed = "https://example.test/file?x=%2F&y=123+456=";
        let entries = [signed.to_owned(), "http://example.test/doc".to_owned()];
        assert_eq!(review_links(&entries).unwrap(), entries.join("\n"));
    }
}
