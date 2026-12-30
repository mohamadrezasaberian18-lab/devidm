//! `devidm get <url> [-c N] [-o DIR] [-n NAME] [--sha256 HEX] [--limit KIB] [--hash]`
//! Ctrl+C pauses (checkpoint kept); running the same command again with `--resume PATH` continues.

mod app;
mod client;
mod mcp;

use devidm_engine::{build_client, job, ClientOptions, JobConfig, JobShared, RateLimiter};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

fn usage() -> ! {
    eprintln!(
        "Devidm {}\n\nSTANDALONE DOWNLOAD (does not need the app):\n  devidm get <URL> [options]\n\nOPTIONS:\n  -c, --connections N   maximum parallel connections; more are added only while they raise the speed (default {})\n  -o, --dir DIR         output folder (default .)\n  -n, --name NAME       output file name\n      --sha256 HEX      verify against an expected SHA-256\n      --hash            compute and print SHA-256\n      --limit KIB       speed limit in KiB/s\n      --resume PATH     continue an interrupted download saved at PATH\n  -H, --header 'K: V'   extra request header (repeatable)\n\n{}",
        env!("CARGO_PKG_VERSION"),
        job::DEFAULT_CONNECTIONS,
        app::USAGE
    );
    std::process::exit(2)
}

#[tokio::main]
async fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match argv.first().map(String::as_str) {
        None | Some("-h" | "--help" | "help") => usage(),
        Some("-V" | "--version") => println!("devidm {}", env!("CARGO_PKG_VERSION")),
        Some("get") => cmd_get(argv.into_iter().skip(1)).await,
        Some("mcp") => mcp::serve_stdio(),
        Some(_) => match tokio::task::spawn_blocking(move || app::run(&argv)).await.unwrap_or_else(|e| Err(e.to_string())) {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        },
    }
}

fn human(b: f64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", U[i])
}

async fn cmd_get(mut args: impl Iterator<Item = String>) {
    let mut url = None;
    let mut cfg = JobConfig::new("", ".");
    let mut limit = 0u64;
    let mut resume = None;
    while let Some(a) = args.next() {
        let mut val = || args.next().unwrap_or_else(|| usage());
        match a.as_str() {
            "-c" | "--connections" => cfg.connections = val().parse().unwrap_or_else(|_| usage()),
            "-o" | "--dir" => cfg.dir = PathBuf::from(val()),
            "-n" | "--name" => cfg.file_name = Some(val()),
            "--sha256" => cfg.expected_sha256 = Some(val()),
            "--hash" => cfg.compute_sha256 = true,
            "--limit" => limit = val().parse().unwrap_or_else(|_| usage()),
            "--resume" => resume = Some(PathBuf::from(val())),
            "-H" | "--header" => {
                let h = val();
                let (k, v) = h.split_once(':').unwrap_or_else(|| usage());
                cfg.headers.push((k.trim().to_string(), v.trim().to_string()));
            }
            "-h" | "--help" => usage(),
            _ if url.is_none() && !a.starts_with('-') => url = Some(a),
            _ => usage(),
        }
    }
    cfg.url = url.unwrap_or_else(|| usage());

    let client = build_client(&ClientOptions::default()).expect("client");
    let shared = JobShared::new();
    let cancel = CancellationToken::new();
    {
        let c = cancel.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            eprintln!("\npausing…");
            c.cancel();
        });
    }
    let reporter = {
        let s = shared.clone();
        tokio::spawn(async move {
            let start = Instant::now();
            let mut last = (Instant::now(), s.downloaded.load(Ordering::Relaxed));
            let mut speed = 0f64;
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let d = s.downloaded.load(Ordering::Relaxed);
                let dt = last.0.elapsed().as_secs_f64();
                let inst = (d - last.1.min(d)) as f64 / dt;
                speed = if speed == 0.0 { inst } else { speed * 0.7 + inst * 0.3 };
                last = (Instant::now(), d);
                let pct = s.total().map(|t| if t == 0 { 100.0 } else { d as f64 * 100.0 / t as f64 });
                eprint!(
                    "\r{:>6} {} / {}  {}/s  conns {}  retries {}  {:.0}s   ",
                    pct.map(|p| format!("{p:.1}%")).unwrap_or_else(|| "?".into()),
                    human(d as f64),
                    s.total().map(|t| human(t as f64)).unwrap_or_else(|| "?".into()),
                    human(speed),
                    s.active_connections.load(Ordering::Relaxed),
                    s.retries.load(Ordering::Relaxed),
                    start.elapsed().as_secs_f64()
                );
                let _ = std::io::stderr().flush();
            }
        })
    };
    let limiter = Arc::new(RateLimiter::new(limit.saturating_mul(1024)));
    let started = Instant::now();
    let res = job::run(&client, &cfg, shared.clone(), resume, cancel, vec![limiter]).await;
    reporter.abort();
    eprintln!();
    match res {
        Ok(out) => {
            let secs = started.elapsed().as_secs_f64();
            println!("saved   {}", out.path.display());
            println!("size    {} ({} bytes)", human(out.size as f64), out.size);
            println!("time    {secs:.2}s  avg {}/s", human(out.size as f64 / secs.max(0.001)));
            if let Some(h) = out.sha256 {
                println!("sha256  {h}{}", if out.checksum_verified { "  (verified)" } else { "" });
            }
        }
        Err(e) => {
            if let Some(p) = shared.final_path.lock().unwrap().clone() {
                eprintln!("partial download kept; continue with: --resume \"{}\"", p.display());
            }
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}
