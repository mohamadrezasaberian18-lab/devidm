#[allow(dead_code)]
mod common;

use common::{random_bytes, start};
use devidm_engine::{AddRequest, Event, GroupTarget, Manager, TaskAction, TaskStatus};
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

fn file(url: &str, dir: &Path) -> AddRequest {
    AddRequest { url: url.into(), dir: Some(dir.into()), start_paused: true, ..Default::default() }
}

fn group(name: &str) -> Option<GroupTarget> {
    Some(GroupTarget::New { name: name.into() })
}

async fn until(test: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(12), async {
        while !test() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("timed out waiting for the queue");
}

#[tokio::test]
async fn validates_before_adding_and_deduplicates_before_starting_any_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let m = Manager::open(dir.path()).unwrap();
    let a = file("https://example.test/a.zip?x=1", dir.path());
    let mut invalid = a.clone();
    invalid.expected_sha256 = Some("wrong".into());
    assert!(m.add_batch(vec![a.clone(), invalid], group("Bad")).is_err());
    assert!(m.add_batch(vec![a.clone(), file("ftp://example.test/b", dir.path())], None).is_err());
    assert!(m.add_batch(vec![a.clone()], group("   ")).is_err());
    assert!(m.add_batch(vec![a.clone()], Some(GroupTarget::Existing { id: 100 })).is_err());
    assert!(m.list().is_empty());
    let existing = m.add(a.clone()).unwrap();
    let b = file("https://example.test/a.zip?x=2", dir.path());
    let mut events = m.subscribe();
    let batch = m
        .add_batch(
            vec![
                a,
                b,
                file("https://EXAMPLE.test/a.zip?x=2#link", dir.path()),
                file("https://example.test/c", dir.path()),
            ],
            group("  Assets  "),
        )
        .unwrap();
    assert_eq!(batch.ids, [2, 3]);
    assert_eq!(batch.skipped, [existing, 2]);
    assert_eq!(batch.skipped_indices, [0, 2]);
    assert_eq!(batch.group.as_ref().unwrap().name, "Assets");
    assert!(matches!(events.recv().await.unwrap(), Event::Batch { tasks, .. } if tasks.len() == 2));
    assert!(m.detail(existing).unwrap().task.group.is_none());
    m.shutdown().await;
}

#[tokio::test]
async fn rename_move_and_ungroup_survive_restarts_and_keep_paths() {
    let dir = tempfile::tempdir().unwrap();
    let m = Manager::open(dir.path()).unwrap();
    let requests =
        ["a", "b", "c"].iter().map(|name| file(&format!("https://example.test/{name}"), dir.path())).collect();
    let r = m.add_batch(requests, group("Photos")).unwrap();
    let id = r.group.unwrap().id;
    m.rename_group(id, "New name".into()).unwrap();
    let extra =
        m.add_batch(vec![file("https://example.test/extra", dir.path())], Some(GroupTarget::Existing { id })).unwrap();
    assert_eq!(extra.group.unwrap().name, "New name");
    m.group_tasks(&[r.ids[1]], None).unwrap();
    m.group_tasks(&[r.ids[2]], group("Other")).unwrap();
    assert!(m.group_tasks(&[r.ids[0], 999], None).is_err());
    m.shutdown().await;
    drop(m);
    let restored = Manager::open(dir.path()).unwrap();
    let all = restored.list();
    assert_eq!(all.len(), 4);
    assert!(all.iter().all(|t| t.dir == dir.path() && t.status == TaskStatus::Paused));
    assert_eq!(all[0].group, all[3].group);
    assert_eq!(all[0].group.as_ref().unwrap().name, "New name");
    assert_eq!(all[1].group.as_ref().unwrap().name, "Other");
    assert!(all[2].group.is_none());
    restored.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_pause_does_not_start_queued_members_or_signal_success() {
    let dir = tempfile::tempdir().unwrap();
    let srv = start(random_bytes(1024 * 1024, 420)).await;
    srv.faults.delay_ms.store(50, Ordering::SeqCst);
    let m = Manager::open(dir.path()).unwrap();
    let mut settings = m.settings();
    settings.max_concurrent = 1;
    m.set_settings(settings).unwrap();
    let mut events = m.subscribe();
    let items = (0..5).map(|i| file(&srv.url(&i.to_string()), dir.path())).collect();
    let batch = m.add_batch(items, group("A")).unwrap();
    let other = m.add(file(&srv.url("other"), dir.path())).unwrap();
    m.manage_tasks(&batch.ids, TaskAction::Resume);
    until(|| m.list().iter().any(|t| t.downloaded > 0)).await;
    assert_eq!(m.list().iter().filter(|t| t.status == TaskStatus::Queued).count(), 4);
    m.manage_tasks(&batch.ids, TaskAction::Pause);
    until(|| m.list().iter().all(|t| t.status == TaskStatus::Paused)).await;
    assert_eq!(srv.faults.requests.load(Ordering::SeqCst), 1);
    let completed = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Event::QueueIdle { completed } = events.recv().await.unwrap() {
                return completed;
            }
        }
    })
    .await
    .unwrap();
    assert!(!completed, "a group pause must never fire a shutdown action");
    srv.faults.delay_ms.store(0, Ordering::SeqCst);
    m.manage_tasks(&batch.ids, TaskAction::Resume);
    until(|| m.list().iter().filter(|t| t.status == TaskStatus::Completed).count() == 5).await;
    assert_eq!(m.detail(other).unwrap().task.status, TaskStatus::Paused);
    let files: Vec<_> = m.list().into_iter().filter_map(|t| t.path).collect();
    m.manage_tasks(&batch.ids, TaskAction::Remove);
    assert_eq!(m.list().len(), 1);
    assert!(files.iter().all(|p| p.exists()), "bulk removal keeps finished files");
    m.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_jobs_with_same_disposition_keep_every_file_intact() {
    let dir = tempfile::tempdir().unwrap();
    let m = Manager::open(dir.path()).unwrap();
    let mut settings = m.settings();
    settings.max_concurrent = 12;
    m.set_settings(settings).unwrap();
    let mut requests = Vec::new();
    let mut expected = Vec::new();
    for i in 1..=12 {
        let data = random_bytes(196_608 + i, i as u64);
        let srv = start(data.clone()).await;
        requests.push(file(&srv.url("same.bin"), dir.path()));
        expected.push(data);
    }
    let ids = m.add_batch(requests, group("Concurrent")).unwrap().ids;
    m.resume_all();
    until(|| !m.has_active()).await;
    let mut unique = HashSet::new();
    for (id, body) in ids.into_iter().zip(expected) {
        let t = m.detail(id).unwrap().task;
        assert_eq!(t.status, TaskStatus::Completed, "{:?}", t.error);
        let p = t.path.unwrap();
        assert!(unique.insert(p.clone()));
        assert!(std::fs::read(p).unwrap() == body, "wrong data for task {id}");
    }
    m.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_preserves_only_work_that_should_resume() {
    let dir = tempfile::tempdir().unwrap();
    let srv = start(random_bytes(2 * 1024 * 1024, 321)).await;
    srv.faults.delay_ms.store(50, Ordering::SeqCst);
    let m = Manager::open(dir.path()).unwrap();
    let mut settings = m.settings();
    settings.max_concurrent = 1;
    m.set_settings(settings).unwrap();
    let requests = (0..4).map(|i| file(&srv.url(&i.to_string()), dir.path())).collect();
    let ids = m.add_batch(requests, group("Overnight")).unwrap().ids;
    m.manage_tasks(&ids[0..3], TaskAction::Resume);
    until(|| m.list().iter().any(|t| t.downloaded > 0)).await;
    m.shutdown().await;
    assert!(m.list().iter().all(|t| t.status != TaskStatus::Downloading));
    drop(m);
    srv.faults.delay_ms.store(0, Ordering::SeqCst);
    let restored = Manager::open(dir.path()).unwrap();
    until(|| !restored.has_active()).await;
    assert_eq!(restored.list().iter().filter(|t| t.status == TaskStatus::Completed).count(), 3);
    assert_eq!(restored.detail(ids[3]).unwrap().task.status, TaskStatus::Paused);
    restored.shutdown().await;
}

#[tokio::test]
async fn pause_immediately_before_quit_is_respected() {
    // Stay on a single-thread runtime so the pause and shutdown precede worker cleanup.
    let dir = tempfile::tempdir().unwrap();
    let srv = start(random_bytes(256 * 1024, 601)).await;
    let m = Manager::open(dir.path()).unwrap();
    let id = m.add(file(&srv.url("paused"), dir.path())).unwrap();
    m.resume(id);
    m.pause(id);
    m.shutdown().await;
    drop(m);
    let restored = Manager::open(dir.path()).unwrap();
    assert_eq!(restored.task(id).unwrap().status, TaskStatus::Paused);
    restored.shutdown().await;
}

#[tokio::test]
async fn a_replacement_address_cannot_receive_another_servers_credentials() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let dir = tempfile::tempdir().unwrap();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = format!("http://{}/new", server.local_addr().unwrap());
    let m = Manager::open(dir.path()).unwrap();
    for same_origin in [false, true] {
        let old = if same_origin { target.replace("/new", "/old") } else { "https://example.test/old".into() };
        let mut req = file(&old, dir.path());
        req.headers = vec![("Cookie".into(), "test=sample".into()), ("Authorization".into(), "Bearer sample".into())];
        let id = m.add(req).unwrap();
        m.refresh_url(id, &target).unwrap();
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), server.accept()).await.unwrap().unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        let text = String::from_utf8(request).unwrap().to_ascii_lowercase();
        assert_eq!(text.contains("cookie: test=sample"), same_origin);
        assert_eq!(text.contains("authorization: bearer sample"), same_origin);
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc").await.unwrap();
        until(|| !m.has_active()).await;
        assert_eq!(m.task(id).unwrap().status, TaskStatus::Completed);
        assert!(m.refresh_url(id, &target).is_err());
    }
    m.shutdown().await;
    let history = std::fs::read_to_string(dir.path().join("tasks.json")).unwrap();
    assert!(!history.contains("Bearer sample") && !history.contains("test=sample"));
}

#[tokio::test]
async fn fast_defaults_match_the_cli_and_keep_saved_preferences() {
    use devidm_engine::{JobConfig, Settings};
    let dir = tempfile::tempdir().unwrap();
    let fresh = Manager::open(dir.path()).unwrap();
    let s = fresh.settings();
    assert_eq!(s.max_concurrent, 6);
    assert_eq!(s.connections_per_download, 32);
    assert_eq!(s.speed_limit_kbps, 0);
    assert_eq!(JobConfig::new("", ".").connections, s.connections_per_download);
    assert!(s.auto_resume);
    assert!(!s.compute_sha256);
    let custom =
        Settings { max_concurrent: 2, connections_per_download: 8, speed_limit_kbps: 250, compute_sha256: true, ..s };
    fresh.set_settings(custom).unwrap();
    fresh.shutdown().await;
    drop(fresh);
    let reopened = Manager::open(dir.path()).unwrap();
    let s = reopened.settings();
    assert_eq!((s.max_concurrent, s.connections_per_download, s.speed_limit_kbps), (2, 8, 250));
    assert!(s.compute_sha256);
    reopened.shutdown().await;

    let partial: Settings = serde_json::from_str(r#"{"max_concurrent":3,"proxy":null}"#).unwrap();
    assert_eq!((partial.max_concurrent, partial.connections_per_download), (3, 32));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_queue_runs_six_tasks_keeps_the_rest_queued_and_verifies_all() {
    let dir = tempfile::tempdir().unwrap();
    let m = Manager::open(dir.path()).unwrap();
    let data = random_bytes(512 * 1024, 172);
    let srv = start(data.clone()).await;
    srv.faults.delay_ms.store(25, Ordering::SeqCst);
    let list = (0..9)
        .map(|n| AddRequest { start_paused: false, ..file(&srv.url(&format!("member-{n}.bin")), dir.path()) })
        .collect();
    let result = m.add_batch(list, group("Default queue")).unwrap();
    assert_eq!(result.ids.len(), 9);
    let started = m.list();
    assert_eq!(started.iter().filter(|t| t.status == TaskStatus::Downloading).count(), 6);
    assert_eq!(started.iter().filter(|t| t.status == TaskStatus::Queued).count(), 3);
    until(|| m.list().iter().all(|t| t.status == TaskStatus::Completed)).await;
    for t in m.list() {
        assert!(std::fs::read(t.path.unwrap()).unwrap() == data);
    }
    m.shutdown().await;
}

#[tokio::test]
async fn settings_from_disk_cannot_disable_the_scheduler_or_overflow_the_rate() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("settings.json"), r#"{"max_concurrent":0,"connections_per_download":999,"speed_limit_kbps":18446744073709551615,"stall_timeout_secs":0}"#).unwrap();
    let m = Manager::open(dir.path()).unwrap();
    let settings = m.settings();
    assert_eq!(settings.max_concurrent, 1);
    assert_eq!(settings.connections_per_download, 32);
    assert_eq!(settings.stall_timeout_secs, 5);
    m.set_settings(settings).unwrap();
    m.shutdown().await;
}

#[tokio::test]
async fn control_preserves_url_order_and_targets_only_the_chosen_group() {
    use devidm_engine::control::handle;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let m = Manager::open(dir.path()).unwrap();
    let srv = start(random_bytes(256 * 1024, 701)).await;
    srv.faults.delay_ms.store(50, Ordering::SeqCst);
    let unrelated = m.add(file(&srv.url("outside"), dir.path())).unwrap();
    let a = json!({"url": srv.url("one"), "dir": dir.path(), "paused": true});
    let b = json!({"url": srv.url("two"), "dir": dir.path(), "paused": true});
    let input = json!({"requests": [a, a, b], "group": {"name": "Batch"}});
    let result = handle(&m, "add_batch", &input).await.unwrap();
    assert_eq!(result[0]["id"], result[1]["id"]);
    assert_eq!(result[1]["duplicate"], true);
    assert_ne!(result[0]["id"], result[2]["id"]);
    let target = json!({"group_id": result[0]["group"]["id"]});
    let listed = handle(&m, "list", &target).await.unwrap();
    assert_eq!(listed["tasks"].as_array().unwrap().len(), 2);
    handle(&m, "resume", &target).await.unwrap();
    assert_eq!(m.task(unrelated).unwrap().status, TaskStatus::Paused);
    assert!(m.has_active());
    handle(&m, "pause", &target).await.unwrap();
    until(|| !m.has_active()).await;
    assert!(m.list().iter().all(|t| t.status == TaskStatus::Paused));
    assert!(handle(&m, "resume", &json!({"group_id": 1, "all": true})).await.is_err());
    assert!(handle(&m, "resume", &json!({"group_id": 500})).await.is_err());
    m.shutdown().await;
}
