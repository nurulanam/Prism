//! Micro-benchmarks of the per-request hot paths: asset serving, IPC dispatch,
//! and ACL resolution. Run with `cargo bench -p rattlekit`.

use std::hint::black_box;
use std::time::Duration;

use criterion::{criterion_group, criterion_main, Criterion};
use rattlekit::acl::Acl;
use rattlekit::assets::{handle, AssetRequest, AssetResolver};
use rattlekit::ipc::{
    handle_raw, parse_invoke, CommandHandler, Invoke, InvokeError, InvokeResponse, WorkerPool,
};
use rattlekit_config::config::Config;

/// A UI-sized embedded asset table: index.html plus a few larger files.
fn embedded() -> &'static [(&'static str, &'static [u8])] {
    // Leaked once per process so the resolver can borrow them as 'static.
    let entries: Vec<(&'static str, &'static [u8])> = vec![
        ("/index.html", b"<!doctype html><h1>bench</h1>".as_slice()),
        ("/main.js", vec![b'x'; 120 * 1024].leak()),
        ("/styles.css", vec![b'y'; 40 * 1024].leak()),
        ("/app.wasm", vec![b'z'; 2 * 1024 * 1024].leak()),
    ];
    Box::leak(entries.into_boxed_slice())
}

fn config() -> Config {
    serde_json::from_str(
        r#"{
          "identifier": "com.example.bench",
          "version": "0.0.1",
          "productName": "Bench",
          "app": { "windows": [{ "label": "main", "title": "Bench" }] }
        }"#,
    )
    .expect("bench config")
}

fn handler(invoke: Invoke) -> InvokeResponse {
    match invoke.command() {
        "echo" => Ok(invoke.payload().clone()),
        "greet" => Ok(serde_json::json!({ "message": "hello" })),
        _ => Err(InvokeError::CommandNotFound),
    }
}

fn bench_assets(c: &mut Criterion) {
    let assets = embedded();
    let resolver = AssetResolver::Embedded(assets);
    let config = config();
    let mut group = c.benchmark_group("assets");
    group
        .measurement_time(Duration::from_secs(2))
        .sample_size(20);

    for (label, path) in [
        ("index.html", "/"),
        ("main.js 120K", "/main.js"),
        ("app.wasm 2M", "/app.wasm"),
        ("miss -> spa fallback", "/some/route"),
        ("404", "/nope.txt"),
    ] {
        group.bench_function(label, |b| {
            let request = AssetRequest::new("GET", "localhost", path);
            b.iter(|| black_box(handle(black_box(&request), &resolver, &config)));
        });
    }

    let dev = AssetResolver::DevDir(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    group.bench_function("devdir miss (canonicalize)", |b| {
        let request = AssetRequest::new("GET", "localhost", "/no-such-file.txt");
        b.iter(|| black_box(handle(black_box(&request), &dev, &config)));
    });
    group.finish();
}

fn bench_ipc(c: &mut Criterion) {
    let mut group = c.benchmark_group("ipc");
    group
        .measurement_time(Duration::from_secs(2))
        .sample_size(20);

    let raw =
        r#"{"id":42,"command":"echo","payload":{"message":"hello","n":7,"tags":["a","b","c"]}}"#;
    group.bench_function("handle_raw echo", |b| {
        b.iter(|| black_box(handle_raw(&handler as &dyn CommandHandler, black_box(raw))));
    });

    let big = serde_json::json!({
        "items": (0..500).map(|i| serde_json::json!({"id": i, "name": format!("item {i}")})).collect::<Vec<_>>()
    });
    let big_raw = serde_json::json!({"id": 7, "command": "echo", "payload": big}).to_string();
    group.bench_function("handle_raw 500-item payload", |b| {
        b.iter(|| {
            black_box(handle_raw(
                &handler as &dyn CommandHandler,
                black_box(&big_raw),
            ))
        });
    });

    // Parsing only: `handle_raw` logs every malformed message, and a bench
    // must not write millions of stderr lines.
    group.bench_function("parse malformed", |b| {
        b.iter(|| black_box(parse_invoke(black_box("not json"))));
    });
    group.finish();
}

/// End-to-end IPC through the real worker pool, ACL included: submit messages
/// and wait for their response scripts.
fn bench_ipc_pool(c: &mut Criterion) {
    use std::sync::Arc;

    let mut group = c.benchmark_group("ipc pool");
    group
        .measurement_time(Duration::from_secs(2))
        .sample_size(20);
    let raw = r#"{"id":42,"command":"greet","payload":{"name":"bench"}}"#;
    // `secret` is allowed and denied in `acl_config`, so the deny wins.
    let denied = r#"{"id":43,"command":"secret","payload":null}"#;
    let big = serde_json::json!({
        "items": (0..500).map(|i| serde_json::json!({"id": i, "name": format!("item {i}")})).collect::<Vec<_>>()
    });
    let big_raw = serde_json::json!({"id": 7, "command": "echo", "payload": big}).to_string();

    // Setup is one roundtrip on a reused pool: 4 concurrent invokes wait for
    // 4 replies, so the bench measures steady-state throughput, not spawn cost.
    // The 2-worker variant mirrors the app default (`ipc::WORKERS`).
    for workers in [2, 4] {
        group.bench_function(
            format!("roundtrip greet x4 concurrent ({workers} workers)"),
            |b| {
                let (tx, rx) = std::sync::mpsc::channel::<String>();
                let pool = WorkerPool::new(workers, move |window: String, script: String| {
                    let _ = (window, tx.send(script));
                });
                let acl = Arc::new(
                    Acl::from_config(&acl_config(), std::path::Path::new(".")).expect("acl"),
                );
                let handler = Arc::new(handler as fn(Invoke) -> InvokeResponse);
                b.iter(|| {
                    for _ in 0..4 {
                        assert!(pool.dispatch(
                            handler.clone(),
                            acl.clone(),
                            "main".into(),
                            raw.into()
                        ));
                    }
                    for _ in 0..4 {
                        black_box(rx.recv().expect("response"));
                    }
                });
            },
        );
    }

    // A denied command is rejected by the ACL on a worker, then delivered.
    group.bench_function("denied command (2 workers)", |b| {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let pool = WorkerPool::new(2, move |window: String, script: String| {
            let _ = (window, tx.send(script));
        });
        let acl =
            Arc::new(Acl::from_config(&acl_config(), std::path::Path::new(".")).expect("acl"));
        let handler = Arc::new(handler as fn(Invoke) -> InvokeResponse);
        b.iter(|| {
            assert!(pool.dispatch(handler.clone(), acl.clone(), "main".into(), denied.into()));
            black_box(rx.recv().expect("response"));
        });
    });

    // A 500-item payload parsed, echoed and re-serialized on a worker.
    group.bench_function("500-item payload (2 workers)", |b| {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let pool = WorkerPool::new(2, move |window: String, script: String| {
            let _ = (window, tx.send(script));
        });
        let acl =
            Arc::new(Acl::from_config(&acl_config(), std::path::Path::new(".")).expect("acl"));
        let handler = Arc::new(handler as fn(Invoke) -> InvokeResponse);
        b.iter(|| {
            assert!(pool.dispatch(handler.clone(), acl.clone(), "main".into(), big_raw.clone()));
            black_box(rx.recv().expect("response"));
        });
    });
    group.finish();
}

/// One capability for windows `main` and `set*`: allow `greet` and `secret`, deny `secret`.
fn acl_config() -> Config {
    serde_json::from_str(
        r#"{
          "identifier": "com.example.bench",
          "version": "0.0.1",
          "productName": "Bench",
          "app": {
            "windows": [{ "label": "main", "title": "Bench" }],
            "security": {
              "capabilities": [{
                "identifier": "bench",
                "windows": ["main", "set*"],
                "permissions": ["allow-greet", "allow-secret", "deny-secret"]
              }]
            }
          }
        }"#,
    )
    .expect("bench acl config")
}

fn bench_acl(c: &mut Criterion) {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let acl = Acl::from_config(&acl_config(), &dir).expect("acl");
    let mut group = c.benchmark_group("acl");
    group
        .measurement_time(Duration::from_secs(2))
        .sample_size(20);
    for (label, window, command) in [
        // `settings` matches the capability's `set*` window glob.
        ("allow hit", "settings", "greet"),
        ("deny win", "main", "secret"),
        ("miss", "main", "other"),
    ] {
        group.bench_function(label, |b| {
            b.iter(|| black_box(acl.resolve(black_box(window), black_box(command))));
        });
    }
    group.finish();
}

criterion_group!(benches, bench_assets, bench_ipc, bench_acl, bench_ipc_pool);
criterion_main!(benches);
