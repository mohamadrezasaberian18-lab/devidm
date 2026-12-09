//! An access token set on a download must go to the address the user chose and nowhere else: when
//! that server redirects to a different host (Hugging Face redirects model files to its CDN), the
//! `Authorization` header must not be forwarded.

use devidm_engine::{AddRequest, Manager, TaskStatus};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn spawn_server(handler: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let h = handler.clone();
            std::thread::spawn(move || {
                let mut s = s;
                let mut buf = [0u8; 8192];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let _ = s.write_all(&h(&req));
            });
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread")]
async fn authorization_is_not_forwarded_to_another_host() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let body = vec![7u8; 5000];
    let body2 = body.clone();
    // "CDN": records every request's headers, serves the file (range-aware enough for a tiny file).
    let cdn = spawn_server(move |req| {
        seen2.lock().unwrap().push(req.to_ascii_lowercase());
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body2.len());
        let mut out = head.into_bytes();
        if !req.starts_with("HEAD") {
            out.extend_from_slice(&body2);
        }
        out
    });
    let origin_seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let os = origin_seen.clone();
    // "Hub": needs the token, then redirects to the CDN on a different port (= different origin).
    let hub = spawn_server(move |req| {
        os.lock().unwrap().push(req.to_ascii_lowercase());
        format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{cdn}/blob/model.bin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
    });

    let dir = std::env::temp_dir().join(format!("devidm-token-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("data")).unwrap();
    let m = Manager::open(&dir.join("data")).unwrap();
    let id = m
        .add(AddRequest {
            url: format!("http://127.0.0.1:{hub}/o/n/resolve/main/model.bin"),
            dir: Some(dir.join("dl")),
            headers: devidm_engine::hf::auth_headers(Some("hf_secret_token")),
            ..Default::default()
        })
        .unwrap();
    let start = Instant::now();
    loop {
        let t = m.list().into_iter().find(|t| t.id == id).unwrap();
        if t.status == TaskStatus::Completed {
            break;
        }
        assert!(t.status != TaskStatus::Failed, "{:?}", t.error);
        assert!(start.elapsed() < Duration::from_secs(30), "timed out");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let hub_reqs = origin_seen.lock().unwrap().clone();
    let cdn_reqs = seen.lock().unwrap().clone();
    assert!(!hub_reqs.is_empty() && hub_reqs.iter().all(|r| r.contains("authorization: bearer hf_secret_token")), "the chosen host gets the token: {hub_reqs:?}");
    assert!(!cdn_reqs.is_empty(), "the redirect was followed");
    assert!(cdn_reqs.iter().all(|r| !r.contains("hf_secret_token") && !r.contains("authorization")), "the other host must never see the token: {cdn_reqs:?}");
    m.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
