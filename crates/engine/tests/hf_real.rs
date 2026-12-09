//! Real Hugging Face tests (internet needed, a few tens of MB), ignored by default:
//!   DEVIDM_MEDIA_TEST_DIR=E:\scratch cargo test -p devidm-engine --test hf_real -- --ignored --nocapture --test-threads=1
//! Uses small public repositories only. No token is used or needed.

use devidm_engine::{Manager, TaskStatus, TaskView};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn scratch(name: &str) -> PathBuf {
    let p = PathBuf::from(std::env::var_os("DEVIDM_MEDIA_TEST_DIR").expect("set DEVIDM_MEDIA_TEST_DIR")).join(name);
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn manager(name: &str) -> (Manager, PathBuf) {
    let root = scratch(name);
    let data = root.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let m = Manager::open(&data).unwrap();
    let mut s = m.settings();
    s.download_dir = root.join("dl");
    m.set_settings(s).unwrap();
    (m, root.join("dl"))
}

async fn finish(m: &Manager, ids: &[u64]) -> Vec<TaskView> {
    let start = Instant::now();
    loop {
        let all: Vec<TaskView> = m.list().into_iter().filter(|t| ids.contains(&t.id)).collect();
        if let Some(f) = all.iter().find(|t| t.status == TaskStatus::Failed) {
            panic!("{} failed: {:?} ({:?})", f.name, f.error, f.error_code);
        }
        if all.len() == ids.len() && all.iter().all(|t| t.status == TaskStatus::Completed) {
            return all;
        }
        assert!(start.elapsed() < Duration::from_secs(300), "timed out");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs internet"]
async fn safetensors_repo_with_checksums() {
    let (m, dl) = manager("hf-safetensors");
    let repo = "https://huggingface.co/hf-internal-testing/tiny-random-gpt2";
    let ins = m.hf_inspect(repo, None).await.expect("inspect");
    println!("[inspect] {} files, {} bytes", ins.files.len(), ins.total_bytes);
    for p in &ins.presets {
        println!("          - {:<44} {} files, {} bytes", p.label, p.paths.len(), p.bytes);
    }
    let preset = ins.presets.iter().find(|p| p.label.starts_with("Safetensors")).expect("safetensors preset");
    assert!(preset.paths.iter().any(|p| p == "model.safetensors") && preset.paths.iter().any(|p| p == "config.json"));

    let added = m.hf_add(repo, &preset.paths, None, None).await.expect("add");
    assert_eq!(added.ids.len(), preset.paths.len());
    let done = finish(&m, &added.ids).await;

    let st = done.iter().find(|t| t.name == "model.safetensors").unwrap();
    assert!(st.checksum_verified, "the LFS SHA-256 from the listing was verified");
    assert_eq!(st.category, "Models");
    let folder = dl.join("Models").join("hf-internal-testing__tiny-random-gpt2");
    assert!(folder.join("model.safetensors").is_file() && folder.join("config.json").is_file(), "saved under Models/owner__name");
    println!("[download] {} files into {}", done.len(), folder.display());

    // Asking again downloads nothing and says why.
    let again = m.hf_add(repo, &preset.paths, None, None).await.unwrap();
    assert!(again.ids.is_empty(), "{again:?}");
    assert_eq!(again.skipped.len(), preset.paths.len());
    println!("[again] skipped: {:?}", again.skipped.first());
    m.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs internet"]
async fn gguf_quantisation_choice() {
    let (m, dl) = manager("hf-gguf");
    let ins = m.hf_inspect("ggml-org/tiny-llamas", None).await.expect("inspect");
    let labels: Vec<&str> = ins.presets.iter().map(|p| p.label.as_str()).collect();
    println!("[inspect] {labels:?}");
    assert!(labels.contains(&"GGUF · stories15M"), "unquantised file is named by its file: {labels:?}");
    let q4 = ins.presets.iter().find(|p| p.label == "GGUF · Q4_0").expect("a Q4_0 choice");
    assert_eq!(q4.paths, vec!["stories15M-q4_0.gguf".to_string()]);
    assert_eq!(q4.bytes, 19_077_344);
    let added = m.hf_add("ggml-org/tiny-llamas", &q4.paths, None, None).await.unwrap();
    let done = finish(&m, &added.ids).await;
    let t = &done[0];
    assert!(t.checksum_verified && t.category == "Models");
    let file = dl.join("Models").join("ggml-org__tiny-llamas").join("stories15M-q4_0.gguf");
    assert_eq!(std::fs::metadata(&file).unwrap().len(), 19_077_344);
    // A real GGUF file starts with the magic "GGUF".
    let mut magic = [0u8; 4];
    std::io::Read::read_exact(&mut std::fs::File::open(&file).unwrap(), &mut magic).unwrap();
    assert_eq!(&magic, b"GGUF");
    println!("[download] {} ({} bytes, GGUF magic ok, checksum verified)", file.display(), 19_077_344);
    m.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs internet"]
async fn errors_are_explained() {
    let (m, _dl) = manager("hf-errors");
    let e = m.hf_inspect("devidm-nobody/this-repo-does-not-exist-123", None).await.unwrap_err().to_string();
    println!("[missing] {e}");
    assert!(e.contains("not found"), "{e}");
    assert!(e.contains("gated"), "401 for a missing repo must still mention gating: {e}");
    let e = m.hf_inspect("https://example.com/a/b", None).await.unwrap_err().to_string();
    assert!(e.contains("not a Hugging Face"), "{e}");
    let e = m.hf_add("ggml-org/tiny-llamas", &["../../escape.txt".to_string()], None, None).await.unwrap_err().to_string();
    println!("[traversal] {e}");
    assert!(e.contains("not a file in this repository"), "{e}");
    m.shutdown().await;
}
