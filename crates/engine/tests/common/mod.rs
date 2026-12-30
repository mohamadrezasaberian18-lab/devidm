//! Minimal HTTP/1.1 test server with fault injection. No external deps.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Default)]
pub struct Faults {
    /// Ignore Range headers (always 200 + full body).
    pub no_range: AtomicBool,
    /// Cap the length of a 206 response, regardless of how much the client asked for.
    pub range_limit: AtomicU64,
    /// Faults for later requests without relying on sleep timing.
    pub later_status: AtomicU32,
    pub later_etag: AtomicU32,
    /// Omit Content-Length (forces unknown-size streaming).
    pub no_length: AtomicBool,
    /// For the first N requests, close the connection after `cut_after` body bytes.
    pub cut_responses: AtomicU32,
    pub cut_after: AtomicU64,
    /// Delay the start of each response to simulate a high-latency host.
    pub header_delay_ms: AtomicU64,
    /// Sleep this many ms per 64 KiB written (throttling).
    pub delay_ms: AtomicU64,
    /// Respond with this status to every request when non-zero.
    pub status: AtomicU32,
    /// Change ETag (simulates file replaced on server).
    pub etag_gen: AtomicU32,
    pub requests: AtomicU32,
    /// Answer 429 when more than this many requests are in flight (0 = unlimited).
    pub max_conns: AtomicU32,
    pub active: AtomicU32,
    /// Total bytes/s across all connections (simulates a saturated line; 0 = unlimited).
    pub line_bps: AtomicU64,
    line_next: Mutex<Option<tokio::time::Instant>>,
}

impl Faults {
    /// Reserve `n` bytes of the shared line and return when they may be sent.
    fn line_slot(&self, n: usize) -> Option<tokio::time::Instant> {
        let bps = self.line_bps.load(Ordering::SeqCst);
        if bps == 0 {
            return None;
        }
        let mut next = self.line_next.lock().unwrap();
        let now = tokio::time::Instant::now();
        let start = next.map_or(now, |t| t.max(now));
        let end = start + Duration::from_secs_f64(n as f64 / bps as f64);
        *next = Some(end);
        Some(end)
    }
}

pub struct TestServer {
    pub base: String,
    pub faults: Arc<Faults>,
    pub body: Arc<Mutex<Arc<Vec<u8>>>>,
}

impl TestServer {
    pub fn url(&self, name: &str) -> String {
        format!("{}/{}", self.base, name)
    }
    pub fn set_body(&self, b: Vec<u8>) {
        *self.body.lock().unwrap() = Arc::new(b);
    }
}

pub fn random_bytes(n: usize, seed: u64) -> Vec<u8> {
    use rand::{RngCore, SeedableRng};
    let mut r = rand::rngs::StdRng::seed_from_u64(seed);
    let mut v = vec![0u8; n];
    r.fill_bytes(&mut v);
    v
}

pub async fn start(body: Vec<u8>) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let faults = Arc::new(Faults::default());
    let body = Arc::new(Mutex::new(Arc::new(body)));
    let (f2, b2) = (faults.clone(), body.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let (f, b) = (f2.clone(), b2.clone());
            tokio::spawn(async move {
                // keep-alive loop
                loop {
                    let mut req = Vec::new();
                    let mut tmp = [0u8; 4096];
                    loop {
                        match sock.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => req.extend_from_slice(&tmp[..n]),
                        }
                        if req.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let request_index = f.requests.fetch_add(1, Ordering::SeqCst);
                    let first = request_index == 0;
                    let text = String::from_utf8_lossy(&req).to_string();
                    let body = b.lock().unwrap().clone();
                    let max = f.max_conns.load(Ordering::SeqCst);
                    let in_flight = f.active.fetch_add(1, Ordering::SeqCst) + 1;
                    struct Guard<'a>(&'a AtomicU32);
                    impl Drop for Guard<'_> { fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); } }
                    let _guard = Guard(&f.active);
                    if max > 0 && in_flight > max {
                        let _ = sock.write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n").await;
                        continue;
                    }
                    let delay = f.header_delay_ms.load(Ordering::SeqCst);
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                    let later_status = f.later_status.load(Ordering::SeqCst);
                    let status = if !first && later_status != 0 { later_status } else { f.status.load(Ordering::SeqCst) };
                    if status != 0 {
                        let resp = format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\n\r\n");
                        let _ = sock.write_all(resp.as_bytes()).await;
                        continue;
                    }
                    let range = text
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|l| l.split_once('=').map(|(_, r)| r.trim().to_string()));
                    let total = body.len() as u64;
                    let later_etag = f.later_etag.load(Ordering::SeqCst);
                    let generation = if !first && later_etag != 0 { later_etag } else { f.etag_gen.load(Ordering::SeqCst) };
                    let etag = format!("\"v{generation}\"");
                    let (code, start, end) = match range.filter(|_| !f.no_range.load(Ordering::SeqCst) && total > 0) {
                        Some(r) => {
                            let (s, e) = r.split_once('-').unwrap();
                            let s: u64 = s.parse().unwrap();
                            let e: u64 = if e.is_empty() { total - 1 } else { e.parse::<u64>().unwrap().min(total - 1) };
                            if s >= total {
                                let resp = format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\n\r\n");
                                let _ = sock.write_all(resp.as_bytes()).await;
                                continue;
                            }
                            let limit = f.range_limit.load(Ordering::SeqCst);
                            (206, s, if limit == 0 { e } else { e.min(s.saturating_add(limit - 1)) })
                        }
                        None => (200, 0, total.saturating_sub(1)),
                    };
                    let len = if total == 0 { 0 } else { end - start + 1 };
                    let mut head = format!(
                        "HTTP/1.1 {code} OK\r\nETag: {etag}\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"test file.bin\"\r\n"
                    );
                    if !f.no_range.load(Ordering::SeqCst) {
                        head.push_str("Accept-Ranges: bytes\r\n");
                    }
                    if code == 206 {
                        head.push_str(&format!("Content-Range: bytes {start}-{end}/{total}\r\n"));
                    }
                    let no_len = f.no_length.load(Ordering::SeqCst);
                    if no_len {
                        head.push_str("Connection: close\r\n");
                    } else {
                        head.push_str(&format!("Content-Length: {len}\r\n"));
                    }
                    head.push_str("\r\n");
                    if sock.write_all(head.as_bytes()).await.is_err() {
                        return;
                    }
                    let slice = if total == 0 { &body[0..0] } else { &body[start as usize..=end as usize] };
                    let is_probe = text.to_ascii_lowercase().contains("range: bytes=0-0");
                    let cut = if !is_probe && request_index < f.cut_responses.load(Ordering::SeqCst) {
                        Some(f.cut_after.load(Ordering::SeqCst) as usize)
                    } else {
                        None
                    };
                    let delay = f.delay_ms.load(Ordering::SeqCst);
                    let mut sent = 0usize;
                    for chunk in slice.chunks(64 * 1024) {
                        let chunk = match cut {
                            Some(c) if sent + chunk.len() > c => &chunk[..c.saturating_sub(sent)],
                            _ => chunk,
                        };
                        if let Some(t) = f.line_slot(chunk.len()) {
                            tokio::time::sleep_until(t).await;
                        }
                        if sock.write_all(chunk).await.is_err() {
                            return;
                        }
                        sent += chunk.len();
                        if cut.is_some_and(|c| sent >= c) {
                            let _ = sock.shutdown().await;
                            return; // abrupt close mid-body
                        }
                        if delay > 0 {
                            tokio::time::sleep(Duration::from_millis(delay)).await;
                        }
                    }
                    if no_len {
                        let _ = sock.shutdown().await;
                        return;
                    }
                }
            });
        }
    });
    TestServer { base: format!("http://{addr}"), faults, body }
}
