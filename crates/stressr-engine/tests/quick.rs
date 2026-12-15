//! Uploads and regexp expectations, against an in-process server that records request bodies.

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{server::conn::http1, service::service_fn, Request, Response};
use hyper_util::rt::TokioIo;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use stressr_engine::scenario::{run_script, ScriptOptions, ScriptReport};
use tokio::net::TcpListener;

type Log = Arc<Mutex<Vec<(String, String)>>>; // (content-type, body as lossy text)

async fn server() -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log: Log = Arc::default();
    let l2 = log.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let log = l2.clone();
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let log = log.clone();
                    async move {
                        let ct =
                            req.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("-").to_string();
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        log.lock().unwrap().push((ct, String::from_utf8_lossy(&body).into_owned()));
                        Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(r#"{"id":"abc123"}"#))))
                    }
                });
                let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), svc).await;
            });
        }
    });
    (format!("http://{addr}"), log)
}

async fn run(flow: &str, base: &str, dir: Option<std::path::PathBuf>) -> ScriptReport {
    let src = format!(
        "config:\n  target: {base}\n  variables: {{ want: abc }}\n  phases:\n    - duration: 1s\n      arrivalCount: 20\nscenarios:\n  - flow:\n{flow}"
    );
    let parsed = stressr_script::parse(&src).unwrap_or_else(|e| panic!("{e}"));
    let mut opts = ScriptOptions::default();
    if let Some(d) = dir {
        opts.base_dir = d;
    }
    run_script(&parsed.script, opts).await.unwrap()
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("stressr-test-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multipart_uploads_send_fields_and_files() {
    let dir = temp_dir("upload");
    std::fs::write(dir.join("hello.txt"), "hi there").unwrap();
    let (base, log) = server().await;
    let flow = "      - post:\n          url: /upload\n          formData:\n            title: Art\n            doc: { fromFile: ./hello.txt }\n";
    let rep = run(flow, &base, Some(dir.clone())).await;
    assert_eq!((rep.requests, rep.failed_requests), (20, 0));

    let log = log.lock().unwrap();
    assert_eq!(log.len(), 20);
    let (ct, body) = &log[0];
    let boundary = ct.strip_prefix("multipart/form-data; boundary=").expect(ct);
    assert!(body.starts_with(&format!("--{boundary}\r\n")), "{body}");
    assert!(body.contains("name=\"title\"\r\n\r\nArt\r\n"), "{body}");
    assert!(
        body.contains("name=\"doc\"; filename=\"hello.txt\"\r\nContent-Type: text/plain\r\n\r\nhi there\r\n"),
        "{body}"
    );
    assert!(body.ends_with(&format!("--{boundary}--\r\n")));
    // every request gets its own boundary
    let mut bounds: Vec<_> = log.iter().map(|(c, _)| c.clone()).collect();
    bounds.sort();
    bounds.dedup();
    assert_eq!(bounds.len(), 20);
    drop(log);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_upload_file_fails_the_request_and_stops_the_user() {
    let dir = temp_dir("missing");
    let (base, log) = server().await;
    let flow = "      - post:\n          url: /upload\n          formData: { doc: { fromFile: ./nope.bin } }\n      - get: { url: /after }\n";
    let rep = run(flow, &base, Some(dir.clone())).await;
    assert_eq!((rep.failed_requests, rep.vus_aborted), (20, 20));
    assert!(log.lock().unwrap().is_empty(), "nothing should reach the server");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn matches_regexp_checks_the_body_text() {
    let (base, _log) = server().await;
    let flow = "      - get:\n          url: /a\n          expect:\n            - matchesRegexp: '\"id\":\"[a-z]+\\d+\"'\n            - matchesRegexp: '{{ want }}'\n      - get:\n          url: /b\n          expect:\n            - matchesRegexp: '^nope$'\n";
    let rep = run(flow, &base, None).await;
    assert_eq!(rep.expect_failures, 20, "only the ^nope$ check fails, once per user");
    assert_eq!(rep.failed_requests, 20);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn log_steps_do_not_disturb_the_flow() {
    let (base, _log) = server().await;
    let rep = run("      - log: \"user wants {{ want }}\"\n      - get: { url: /a }\n", &base, None).await;
    assert_eq!((rep.requests, rep.failed_requests, rep.vus_completed), (20, 0, 20));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_can_be_stopped_early_and_still_reports() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (base, _log) = server().await;
    let src = format!(
        "config:\n  target: {base}\n  phases:\n    - duration: 30s\n      arrivalRate: 50\nscenarios:\n  - flow:\n      - get: {{ url: /a }}\n      - think: 20\n      - get: {{ url: /b }}\n"
    );
    let parsed = stressr_script::parse(&src).unwrap_or_else(|e| panic!("{e}"));
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        c2.store(true, Ordering::Relaxed);
    });
    let started = std::time::Instant::now();
    let r = stressr_engine::scenario::run_script_result(
        &parsed.script,
        ScriptOptions { cancel: Some(cancel), ..ScriptOptions::default() },
    )
    .await
    .unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(6), "took {:?}", started.elapsed());
    assert!(r.stopped_early);
    assert!(r.vus_started > 20 && r.vus_started < 150, "{}", r.vus_started);
    assert_eq!(r.vus_aborted, 0, "users cut short are not counted as aborted");
    assert_eq!(r.vus_completed, 0);
    assert!(r.overall.count() >= r.vus_started, "the first request of every started user ran");
    assert!(r.report().stopped_early);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failure_causes_are_reported() {
    // a port nothing listens on
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let src = format!(
        "config:\n  target: http://127.0.0.1:{port}\n  phases:\n    - duration: 1s\n      arrivalRate: 3\nscenarios:\n  - flow:\n      - get: {{ url: / }}\n"
    );
    let parsed = stressr_script::parse(&src).unwrap_or_else(|e| panic!("{e}"));
    let r = stressr_engine::scenario::run_script_result(&parsed.script, ScriptOptions::default()).await.unwrap();
    assert!(r.failed >= 3, "{}", r.failed);
    let report = r.report();
    assert_eq!(report.error_causes.len(), 1, "{:?}", report.error_causes);
    assert_eq!(report.error_causes[0].0, "connection refused", "{:?}", report.error_causes);
    assert_eq!(report.error_causes[0].1, r.failed);
}
