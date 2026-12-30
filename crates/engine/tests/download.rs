mod common;

use common::{random_bytes, start};
use devidm_engine::job::{self, sha256_file};
use devidm_engine::{build_client, ClientOptions, EngineError, JobConfig, JobShared, RateLimiter};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn cfg(url: String, dir: &std::path::Path) -> JobConfig {
    let mut c = JobConfig::new(url, dir);
    c.min_segment = 256 * 1024;
    c.max_retries = 5;
    c.stall_timeout = Duration::from_secs(5);
    c
}

async fn run(c: &JobConfig) -> devidm_engine::Result<devidm_engine::JobOutcome> {
    let client = build_client(&ClientOptions::default()).unwrap();
    job::run(&client, c, JobShared::new(), None, CancellationToken::new(), vec![]).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn segmented_download_is_byte_exact() {
    let body = random_bytes(12 * 1024 * 1024 + 12345, 1);
    let srv = start(body.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(srv.url("file.bin"), dir.path());
    c.compute_sha256 = true;
    let out = run(&c).await.unwrap();
    assert_eq!(out.path.file_name().unwrap(), "test file.bin"); // Content-Disposition honoured
    assert_eq!(std::fs::read(&out.path).unwrap(), body);
    assert_eq!(out.size, body.len() as u64);
    // no leftovers
    let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 1, "{names:?}");
    let expected = sha256_file(&out.path, &CancellationToken::new()).unwrap();
    assert_eq!(out.sha256.unwrap(), expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expected_checksum_verified_and_mismatch_rejected() {
    let body = random_bytes(3 * 1024 * 1024, 2);
    let srv = start(body.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let good = {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(&body))
    };
    let mut c = cfg(srv.url("a.bin"), dir.path());
    c.expected_sha256 = Some(good.to_uppercase());
    let out = run(&c).await.unwrap();
    assert!(out.checksum_verified);

    let mut c = cfg(srv.url("b.bin"), dir.path());
    c.file_name = Some("bad.bin".into());
    c.expected_sha256 = Some("00".repeat(32));
    let err = run(&c).await.unwrap_err();
    assert!(matches!(err, EngineError::ChecksumMismatch { .. }), "{err}");
    // A file that failed verification is never presented as complete.
    assert!(!dir.path().join("bad.bin").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovers_from_dropped_connections() {
    let body = random_bytes(8 * 1024 * 1024, 3);
    let srv = start(body.clone()).await;
    srv.faults.cut_responses.store(6, Ordering::SeqCst);
    srv.faults.cut_after.store(300 * 1024, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let client = build_client(&ClientOptions::default()).unwrap();
    let shared = JobShared::new();
    let out = job::run(&client, &cfg(srv.url("x.bin"), dir.path()), shared.clone(), None, CancellationToken::new(), vec![])
        .await
        .unwrap();
    assert_eq!(std::fs::read(&out.path).unwrap(), body);
    assert!(shared.retries.load(Ordering::Relaxed) >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_without_range_support() {
    let body = random_bytes(2 * 1024 * 1024 + 7, 4);
    let srv = start(body.clone()).await;
    srv.faults.no_range.store(true, Ordering::SeqCst);
    srv.faults.cut_responses.store(1, Ordering::SeqCst); // one interruption → must restart from 0
    srv.faults.cut_after.store(500 * 1024, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let out = run(&cfg(srv.url("n.bin"), dir.path())).await.unwrap();
    assert_eq!(std::fs::read(&out.path).unwrap(), body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_length_stream() {
    let body = random_bytes(1024 * 1024 + 99, 5);
    let srv = start(body.clone()).await;
    srv.faults.no_range.store(true, Ordering::SeqCst);
    srv.faults.no_length.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let out = run(&cfg(srv.url("u.bin"), dir.path())).await.unwrap();
    assert_eq!(std::fs::read(&out.path).unwrap(), body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn empty_file() {
    let srv = start(Vec::new()).await;
    let dir = tempfile::tempdir().unwrap();
    let out = run(&cfg(srv.url("empty.bin"), dir.path())).await.unwrap();
    assert_eq!(std::fs::metadata(&out.path).unwrap().len(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_and_resume_continues_from_checkpoint() {
    let body = random_bytes(6 * 1024 * 1024, 6);
    let srv = start(body.clone()).await;
    srv.faults.delay_ms.store(150, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let c = cfg(srv.url("p.bin"), dir.path());
    let client = build_client(&ClientOptions::default()).unwrap();

    let shared = JobShared::new();
    let cancel = CancellationToken::new();
    let h = {
        let (client, c, shared, cancel) = (client.clone(), c.clone(), shared.clone(), cancel.clone());
        tokio::spawn(async move { job::run(&client, &c, shared, None, cancel, vec![]).await })
    };
    tokio::time::sleep(Duration::from_millis(400)).await;
    cancel.cancel();
    let err = h.await.unwrap().unwrap_err();
    assert!(matches!(err, EngineError::Cancelled));
    let path = shared.final_path.lock().unwrap().clone().unwrap();
    let paused_at = shared.downloaded.load(Ordering::Relaxed);
    assert!(paused_at > 0 && paused_at < body.len() as u64, "paused_at={paused_at}");
    assert!(devidm_engine::fsutil::meta_path_for(&path).exists());

    srv.faults.delay_ms.store(0, Ordering::SeqCst);
    let shared2 = JobShared::new();
    let out = job::run(&client, &c, shared2.clone(), Some(path.clone()), CancellationToken::new(), vec![]).await.unwrap();
    assert_eq!(out.path, path);
    assert_eq!(std::fs::read(&out.path).unwrap(), body);
    assert!(!devidm_engine::fsutil::meta_path_for(&path).exists());
    assert!(shared2.notices.lock().unwrap().is_empty(), "resume should not restart");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changed_remote_file_restarts_safely() {
    let body = random_bytes(4 * 1024 * 1024, 7);
    let srv = start(body.clone()).await;
    srv.faults.delay_ms.store(150, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let c = cfg(srv.url("c.bin"), dir.path());
    let client = build_client(&ClientOptions::default()).unwrap();
    let shared = JobShared::new();
    let cancel = CancellationToken::new();
    let h = {
        let (client, c, shared, cancel) = (client.clone(), c.clone(), shared.clone(), cancel.clone());
        tokio::spawn(async move { job::run(&client, &c, shared, None, cancel, vec![]).await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    cancel.cancel();
    let _ = h.await.unwrap();
    let path = shared.final_path.lock().unwrap().clone().unwrap();

    // Server now serves a different file with a new ETag.
    let new_body = random_bytes(4 * 1024 * 1024, 8);
    srv.set_body(new_body.clone());
    srv.faults.etag_gen.store(1, Ordering::SeqCst);
    srv.faults.delay_ms.store(0, Ordering::SeqCst);
    let shared2 = JobShared::new();
    let out = job::run(&client, &c, shared2.clone(), Some(path), CancellationToken::new(), vec![]).await.unwrap();
    assert_eq!(std::fs::read(&out.path).unwrap(), new_body, "must not mix old and new bytes");
    assert!(!shared2.notices.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_link_is_reported() {
    let srv = start(random_bytes(1000, 9)).await;
    srv.faults.status.store(403, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let err = run(&cfg(srv.url("e.bin"), dir.path())).await.unwrap_err();
    assert!(matches!(err, EngineError::LinkExpired(403)), "{err}");
    assert_eq!(err.code(), "link_expired");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn filename_conflicts_never_overwrite() {
    let body = random_bytes(100_000, 10);
    let srv = start(body.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("test file.bin"), b"existing user file").unwrap();
    let out = run(&cfg(srv.url("f.bin"), dir.path())).await.unwrap();
    assert_eq!(out.path.file_name().unwrap(), "test file (1).bin");
    assert_eq!(std::fs::read(dir.path().join("test file.bin")).unwrap(), b"existing user file");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rate_limit_is_respected() {
    let body = random_bytes(1024 * 1024, 11);
    let srv = start(body.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let client = build_client(&ClientOptions::default()).unwrap();
    let limiter = Arc::new(RateLimiter::new(512 * 1024)); // 512 KiB/s → ~2s for 1 MiB
    let t = Instant::now();
    let out = job::run(&client, &cfg(srv.url("r.bin"), dir.path()), JobShared::new(), None, CancellationToken::new(), vec![limiter])
        .await
        .unwrap();
    let secs = t.elapsed().as_secs_f64();
    assert_eq!(std::fs::read(&out.path).unwrap(), body);
    assert!(secs > 1.5 && secs < 4.0, "took {secs}s");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dynamic_splitting_when_resuming_with_more_connections() {
    let body = random_bytes(8 * 1024 * 1024, 12);
    let srv = start(body.clone()).await;
    srv.faults.delay_ms.store(20, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let client = build_client(&ClientOptions::default()).unwrap();
    let mut c = cfg(srv.url("s.bin"), dir.path());
    c.connections = 1;
    let shared = JobShared::new();
    let cancel = CancellationToken::new();
    let h = {
        let (client, c, shared, cancel) = (client.clone(), c.clone(), shared.clone(), cancel.clone());
        tokio::spawn(async move { job::run(&client, &c, shared, None, cancel, vec![]).await })
    };
    tokio::time::sleep(Duration::from_millis(400)).await;
    cancel.cancel();
    let _ = h.await.unwrap();
    assert_eq!(shared.segments.lock().unwrap().len(), 1);
    let path = shared.final_path.lock().unwrap().clone().unwrap();

    srv.faults.delay_ms.store(2, Ordering::SeqCst);
    c.connections = 6;
    let shared2 = JobShared::new();
    let out = job::run(&client, &c, shared2.clone(), Some(path), CancellationToken::new(), vec![]).await.unwrap();
    assert_eq!(std::fs::read(&out.path).unwrap(), body);
    let n = shared2.segments.lock().unwrap().len();
    assert!(n >= 4, "idle connections should have split the remaining range, got {n} segments");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adapts_to_server_connection_limit() {
    // Server allows 2 concurrent requests and answers 429 to the rest (seen on real CDNs).
    let body = random_bytes(8 * 1024 * 1024, 13);
    let srv = start(body.clone()).await;
    srv.faults.max_conns.store(2, Ordering::SeqCst);
    srv.faults.delay_ms.store(5, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(srv.url("t.bin"), dir.path());
    c.connections = 16;
    c.max_retries = 3; // must not fail even with few retries: excess connections retire
    let client = build_client(&ClientOptions::default()).unwrap();
    let shared = JobShared::new();
    let t = Instant::now();
    let out = job::run(&client, &c, shared.clone(), None, CancellationToken::new(), vec![]).await.unwrap();
    assert_eq!(std::fs::read(&out.path).unwrap(), body);
    assert!(t.elapsed() < Duration::from_secs(20), "took {:?}", t.elapsed());
    assert!(shared.notices.lock().unwrap().iter().any(|n| n.contains("limits parallel connections")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adds_connections_while_speed_rises() {
    // Each connection is capped (~0.65 MB/s); the loopback "line" is not. Throughput keeps
    // rising with every connection, so the controller should climb towards the maximum.
    let body = random_bytes(64 * 1024 * 1024, 14);
    let srv = start(body.clone()).await;
    srv.faults.delay_ms.store(100, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(srv.url("u.bin"), dir.path());
    c.connections = 16;
    c.min_segment = 1024 * 1024;
    let client = build_client(&ClientOptions::default()).unwrap();
    let shared = JobShared::new();
    let out = job::run(&client, &c, shared.clone(), None, CancellationToken::new(), vec![]).await.unwrap();
    assert_eq!(std::fs::read(&out.path).unwrap(), body);
    let peak = shared.peak_connections.load(Ordering::Relaxed);
    assert!(peak >= 12, "expected the ramp to reach >= 12 connections, peaked at {peak}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stops_adding_connections_when_line_is_full() {
    // The line (shared by all connections) is the bottleneck: more connections cannot help.
    let body = random_bytes(24 * 1024 * 1024, 15);
    let srv = start(body.clone()).await;
    srv.faults.line_bps.store(3 * 1024 * 1024, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(srv.url("v.bin"), dir.path());
    c.connections = 32;
    c.min_segment = 1024 * 1024;
    let client = build_client(&ClientOptions::default()).unwrap();
    let shared = JobShared::new();
    let t = Instant::now();
    let out = job::run(&client, &c, shared.clone(), None, CancellationToken::new(), vec![]).await.unwrap();
    assert_eq!(std::fs::read(&out.path).unwrap(), body);
    let peak = shared.peak_connections.load(Ordering::Relaxed);
    assert!(peak <= 6, "a saturated line should stop the ramp early, peaked at {peak}");
    // and the line must still be used fully: 24 MiB at 3 MiB/s = 8 s
    assert!(t.elapsed() < Duration::from_secs(11), "took {:?}", t.elapsed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uses_the_first_response_for_small_and_non_range_files() {
    for (no_range, size) in [(false, 192 * 1024), (false, 1024 * 1024), (true, 2 * 1024 * 1024)] {
        let body = random_bytes(size, 51);
        let srv = start(body.clone()).await;
        srv.faults.no_range.store(no_range, Ordering::SeqCst);
        let dir = tempfile::tempdir().unwrap();
        let out = run(&cfg(srv.url("first.bin"), dir.path())).await.unwrap();
        assert_eq!(srv.faults.requests.load(Ordering::SeqCst), 1);
        assert!(std::fs::read(out.path).unwrap() == body);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bounded_first_request_continues_at_the_next_byte_without_retry() {
    // A host may return a shorter range than requested. The continuation
    // must start at the actual response boundary even with zero retries.
    let body = random_bytes(384 * 1024 + 17, 52);
    let srv = start(body.clone()).await;
    srv.faults.range_limit.store(256 * 1024, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(srv.url("large.bin"), dir.path());
    c.max_retries = 0;
    let out = run(&c).await.unwrap();
    assert_eq!(srv.faults.requests.load(Ordering::SeqCst), 2);
    assert!(std::fs::read(out.path).unwrap() == body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fast_first_range_does_not_split_peers_still_waiting_for_headers() {
    let body = random_bytes(4 * 1024 * 1024, 604);
    let srv = start(body.clone()).await;
    srv.faults.header_delay_ms.store(150, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let c = JobConfig::new(srv.url("delayed.bin"), dir.path());
    let out = run(&c).await.unwrap();
    assert_eq!(srv.faults.requests.load(Ordering::SeqCst), 4);
    assert!(std::fs::read(out.path).unwrap() == body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_mib_is_followed_by_only_the_missing_tail() {
    let body = random_bytes(1536 * 1024, 605);
    let srv = start(body.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = JobConfig::new(srv.url("tail.bin"), dir.path());
    c.max_retries = 0;
    let out = run(&c).await.unwrap();
    assert_eq!(srv.faults.requests.load(Ordering::SeqCst), 2);
    assert!(std::fs::read(out.path).unwrap() == body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pausing_with_a_low_speed_limit_is_immediate_and_recoverable() {
    let body = random_bytes(1024 * 1024, 53);
    let srv = start(body.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let c = cfg(srv.url("limited.bin"), dir.path());
    let client = build_client(&ClientOptions::default()).unwrap();
    let shared = JobShared::new();
    let limiter = Arc::new(RateLimiter::new(1024));
    let cancel = CancellationToken::new();
    let job = {
        let (client, cfg, state, token, limit) = (client.clone(), c.clone(), shared.clone(), cancel.clone(), limiter.clone());
        tokio::spawn(async move { job::run(&client, &cfg, state, None, token, vec![limit]).await })
    };
    tokio::time::timeout(Duration::from_secs(3), async {
        while shared.active_connections.load(Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), job).await.unwrap().unwrap();
    assert!(matches!(result, Err(EngineError::Cancelled)));
    assert!(shared.downloaded.load(Ordering::Relaxed) <= body.len() as u64);
    limiter.set_rate(0);
    let path = shared.final_path.lock().unwrap().clone();
    let out = job::run(&client, &c, JobShared::new(), path, CancellationToken::new(), vec![limiter]).await.unwrap();
    assert!(std::fs::read(out.path).unwrap() == body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lifting_a_limit_wakes_an_existing_waiter() {
    let limiter = Arc::new(RateLimiter::new(10));
    let waiter = {
        let limiter = limiter.clone();
        tokio::spawn(async move { limiter.acquire(1_000_000).await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    limiter.set_rate(0);
    tokio::time::timeout(Duration::from_secs(1), waiter).await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_changed_entity_mid_transfer_even_when_size_matches() {
    let srv = start(random_bytes(1024 * 1024, 54)).await;
    srv.faults.range_limit.store(256 * 1024, Ordering::SeqCst);
    srv.faults.later_etag.store(2, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(srv.url("change.bin"), dir.path());
    c.connections = 1;
    let err = run(&c).await.unwrap_err();
    assert!(matches!(err, EngineError::RemoteChanged), "{err}");
    assert!(!dir.path().join("test file.bin").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn throttled_last_worker_reports_failure_instead_of_pause() {
    let srv = start(random_bytes(512 * 1024, 55)).await;
    srv.faults.range_limit.store(256 * 1024, Ordering::SeqCst);
    srv.faults.later_status.store(429, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(srv.url("throttled.bin"), dir.path());
    c.connections = 1;
    c.max_retries = 0;
    let err = run(&c).await.unwrap_err();
    assert!(matches!(err, EngineError::Throttled(429)), "{err}");
}

#[tokio::test]
async fn single_connection_reuses_one_open_ended_get_for_a_large_file() {
    let body = random_bytes(3 * 1024 * 1024 + 17, 823);
    let srv = start(body.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(srv.url("large.bin"), dir.path());
    c.connections = 1;
    let out = run(&c).await.unwrap();
    assert_eq!(srv.faults.requests.load(Ordering::SeqCst), 1);
    assert!(std::fs::read(out.path).unwrap() == body);
}

#[tokio::test]
async fn a_failed_hash_invalidates_even_a_complete_checkpoint() {
    use devidm_engine::fsutil::{meta_path_for, part_path_for};
    use sha2::Digest;
    let body = random_bytes(384 * 1024, 832);
    let srv = start(body.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(srv.url("verified.bin"), dir.path());
    c.expected_sha256 = Some(hex::encode(sha2::Sha256::digest(&body)));
    let path = dir.path().join("verified.bin");
    let part = part_path_for(&path);
    let meta = meta_path_for(&path);
    std::fs::write(&part, vec![0; body.len()]).unwrap();
    let cp = serde_json::json!({
        "version": 1, "url": &c.url, "accepts_ranges": true, "total": body.len(),
        "etag": "\"v0\"", "last_modified": null,
        "segments": [{"start":0, "pos":body.len(), "end":body.len() - 1}]
    });
    std::fs::write(&meta, serde_json::to_vec(&cp).unwrap()).unwrap();
    let client = build_client(&ClientOptions::default()).unwrap();
    let resume = || job::run(&client, &c, JobShared::new(), Some(path.clone()), CancellationToken::new(), vec![]);
    let err = resume().await.unwrap_err();
    assert!(matches!(err, EngineError::ChecksumMismatch { .. }), "{err}");
    assert!(!meta.exists());
    assert!(!path.exists());
    let verified = resume().await.unwrap();
    assert!(verified.checksum_verified);
    assert!(std::fs::read(verified.path).unwrap() == body);
}
