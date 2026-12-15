//! End-to-end scenario tests against an in-process HTTP server.

use bytes::Bytes;
use http_body_util::Full;
use hyper::{server::conn::http1, service::service_fn, Request, Response};
use hyper_util::rt::TokioIo;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use stressr_engine::scenario::{run_script, ScriptOptions, ScriptReport};
use tokio::net::TcpListener;

type Log = Arc<Mutex<Vec<String>>>;

/// Starts a demo server; returns its base URL and a log of "METHOD path?query ctype" lines.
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
                        let pq = req.uri().path_and_query().map(|p| p.as_str().to_string()).unwrap_or_default();
                        let ct =
                            req.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("-").to_string();
                        log.lock().unwrap().push(format!("{} {} {}", req.method(), pq, ct));
                        let path = req.uri().path().to_string();
                        let (status, body) = match path.as_str() {
                            "/items" => (200, r#"{"items":[{"id":7}],"name":"x"}"#.to_string()),
                            "/boom" => (500, "{}".to_string()),
                            "/empty" => (200, "{}".to_string()),
                            _ => (200, format!(r#"{{"path":"{path}"}}"#)),
                        };
                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(status)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(body)))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), svc).await;
            });
        }
    });
    (format!("http://{addr}"), log)
}

async fn run(yaml: &str, base: &str) -> ScriptReport {
    let src = yaml.replace("BASE", base);
    let parsed = stressr_script::parse(&src).unwrap_or_else(|e| panic!("{e}"));
    run_script(&parsed.script, ScriptOptions::default()).await.unwrap()
}

const HEAD: &str = "config:\n  target: BASE\n  phases:\n    - duration: 1s\n      arrivalCount: 20\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn happy_path_runs_every_step_with_capture_expect_and_loop() {
    let (base, log) = server().await;
    let rep = run(
        &format!(
            "{HEAD}scenarios:
  - flow:
      - get:
          url: /items
          expect:
            - statusCode: 200
            - contentType: json
            - hasProperty: name
          capture:
            json: $.items[0].id
            as: id
      - loop:
          - get: {{ url: \"/item/{{{{ id }}}}\", name: detail }}
        count: 3
"
        ),
        &base,
    )
    .await;
    assert_eq!(rep.vus_started, 20);
    assert_eq!(rep.vus_completed, 20);
    assert_eq!(rep.requests, 20 * 4);
    assert_eq!(rep.failed_requests, 0);
    assert_eq!(rep.expect_failures + rep.capture_failures + rep.missing_vars, 0);
    assert_eq!(rep.label("detail").unwrap().requests, 60);
    // captured id was substituted into the path
    assert!(log.lock().unwrap().iter().filter(|l| l.starts_with("GET /item/7 ")).count() == 60);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failure_semantics() {
    let (base, _log) = server().await;
    let rep = run(
        &format!(
            "{HEAD}scenarios:
  - flow:
      - get: {{ url: /boom, name: boom }}
      - get:
          url: /empty
          name: wants_201
          expect: [{{ statusCode: 201 }}]
      - get:
          url: /empty
          name: strict
          capture: {{ json: $.nothing, as: x }}
      - get: {{ url: /never, name: never }}
"
        ),
        &base,
    )
    .await;
    // 500 without a statusCode expectation fails but the flow continues;
    // failed expect is counted but continues; strict capture failure aborts.
    assert_eq!(rep.vus_aborted, 20);
    assert_eq!(rep.vus_completed, 0);
    assert_eq!(rep.requests, 60);
    assert_eq!(rep.failed_requests, 60);
    assert_eq!(rep.expect_failures, 20);
    assert_eq!(rep.capture_failures, 20);
    assert!(rep.label("never").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explicit_status_expectation_accepts_error_codes() {
    let (base, _log) = server().await;
    let rep = run(
        &format!("{HEAD}scenarios:\n  - flow:\n      - get:\n          url: /boom\n          expect: [{{ statusCode: 500 }}]\n"),
        &base,
    )
    .await;
    assert_eq!(rep.failed_requests, 0);
    assert_eq!(rep.vus_completed, 20);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ensure_checks_decide_pass_or_fail() {
    let (base, _log) = server().await;
    let pass = run(
        &format!("{HEAD}  ensure:\n    maxErrorRate: 1\n    thresholds:\n      - http.response_time.p99: 5000\nscenarios:\n  - flow:\n      - get: {{ url: /empty }}\n"),
        &base,
    )
    .await;
    assert!(pass.passed(), "{:?}", pass.checks.iter().map(|c| (&c.name, c.actual)).collect::<Vec<_>>());
    assert_eq!(pass.checks.len(), 2);

    let fail = run(
        &format!("{HEAD}  ensure:\n    maxErrorRate: 1\nscenarios:\n  - flow:\n      - get: {{ url: /boom }}\n"),
        &base,
    )
    .await;
    assert!(!fail.passed());
    assert_eq!(fail.error_rate_pct, 100.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bodies_headers_query_and_payload() {
    let dir = std::env::temp_dir().join(format!("stressr-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("p.csv"), "name\nann\n\"b,ob\"\n").unwrap();

    let (base, log) = server().await;
    let src = format!(
        "{HEAD}  payload:\n    path: p.csv\n    fields: [name]\n    skipHeader: true\n    order: sequence\nscenarios:
  - flow:
      - post:
          url: /submit
          qs: {{ who: \"{{{{ name }}}}\", q: \"a b&c\" }}
          json: {{ n: \"{{{{ name }}}}\", k: 1 }}
      - put:
          url: /form
          form: {{ f: \"x y\" }}
          headers: {{ content-type: application/x-custom }}
"
    )
    .replace("BASE", &base);
    let parsed = stressr_script::parse(&src).unwrap_or_else(|e| panic!("{e}"));
    let opts = ScriptOptions { base_dir: dir.clone(), ..ScriptOptions::default() };
    let rep = run_script(&parsed.script, opts).await.unwrap();
    assert_eq!(rep.vus_completed, 20);

    let log = log.lock().unwrap().clone();
    let posts: Vec<_> = log.iter().filter(|l| l.starts_with("POST ")).collect();
    assert_eq!(posts.len(), 20);
    // sequence order alternates the two rows, and values are percent-encoded
    assert_eq!(posts.iter().filter(|l| l.contains("q=a%20b%26c&who=ann")).count(), 10);
    assert_eq!(posts.iter().filter(|l| l.contains("q=a%20b%26c&who=b%2Cob")).count(), 10);
    assert!(posts.iter().all(|l| l.ends_with("application/json")));
    // an explicit content-type header wins over the default for form bodies
    assert!(log.iter().filter(|l| l.starts_with("PUT /form")).all(|l| l.ends_with("application/x-custom")));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreachable_target_counts_failures_and_aborts() {
    // Nothing listens on port 1.
    let rep = run(
        &format!("{HEAD}scenarios:\n  - flow:\n      - get: {{ url: /a }}\n      - get: {{ url: /b }}\n"),
        "http://127.0.0.1:1",
    )
    .await;
    assert_eq!(rep.vus_aborted, 20);
    assert_eq!(rep.requests, 20); // second step never reached
    assert_eq!(rep.failed_requests, 20);
    assert_eq!(rep.error_rate_pct, 100.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_payload_path_is_a_clear_error() {
    let parsed = stressr_script::parse(&format!(
        "{HEAD}  payload:\n    path: does-not-exist.csv\n    fields: [a]\nscenarios:\n  - flow:\n      - get: {{ url: /a }}\n"
    ).replace("BASE", "http://127.0.0.1:1")).unwrap();
    let err = run_script(&parsed.script, ScriptOptions::default()).await.err().unwrap();
    assert!(err.to_string().contains("does-not-exist.csv"), "{err}");
}

// ---------------------------------------------------------------------------
// Distribution: shards, merge, start time
// ---------------------------------------------------------------------------

use std::time::{Duration, Instant, SystemTime};
use stressr_engine::result::{RunResult, ShardInfo};
use stressr_engine::scenario::run_script_result;

const MIXED: &str = "config:
  target: BASE
  phases:
    - duration: 1s
      arrivalCount: 40
  ensure:
    maxErrorRate: 10
    thresholds:
      - http.response_time.p99: 5000
scenarios:
  - weight: 1
    flow:
      - get: { url: /a, name: a }
  - weight: 1
    flow:
      - get: { url: /b, name: b }
      - get: { url: /c, name: c }
";

async fn result(base: &str, shard: Option<(u32, u32)>) -> RunResult {
    let parsed = stressr_script::parse(&MIXED.replace("BASE", base)).unwrap();
    let opts =
        ScriptOptions { shard: shard.map(|(index, count)| ShardInfo { index, count }), ..ScriptOptions::default() };
    run_script_result(&parsed.script, opts).await.unwrap()
}

fn label_counts(r: &RunResult) -> Vec<(String, u64)> {
    r.by_label.iter().map(|(k, v)| (k.clone(), v.count())).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shards_add_up_to_the_unsharded_run() {
    let (base, _log) = server().await;
    let full = result(&base, None).await;

    let mut parts = Vec::new();
    for k in 1..=3 {
        parts.push(result(&base, Some((k, 3))).await);
    }
    // 40 arrivals split by index modulo 3: 14 + 13 + 13
    assert_eq!(parts.iter().map(|p| p.planned_arrivals).collect::<Vec<_>>(), vec![14, 13, 13]);

    let mut merged = parts[0].clone();
    merged.merge(&parts[1]).unwrap();
    assert_eq!(merged.missing_shards(), vec![3]);
    merged.merge(&parts[2]).unwrap();
    assert!(merged.missing_shards().is_empty());

    // Same seed + same global arrival index => the same scenario is chosen, so the
    // union of the shards is exactly the unsharded run.
    assert_eq!(merged.planned_arrivals, full.planned_arrivals);
    assert_eq!(merged.vus_started, full.vus_started);
    assert_eq!(merged.vus_completed, full.vus_completed);
    assert_eq!(merged.overall.count(), full.overall.count());
    assert_eq!(label_counts(&merged), label_counts(&full));
    assert_eq!(merged.shards.iter().map(|s| s.index).collect::<Vec<_>>(), vec![1, 2, 3]);

    let rep = merged.report();
    assert!(rep.passed());
    assert_eq!(rep.checks.len(), 2);
    assert!(rep.missing_shards.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn result_json_roundtrip_and_merge_refusals() {
    let (base, _log) = server().await;
    let a = result(&base, Some((1, 3))).await;
    let c = result(&base, Some((3, 3))).await;

    // JSON round trip keeps counts, histograms and settings
    let back = RunResult::from_json(&a.to_json()).unwrap();
    assert_eq!(back.overall.count(), a.overall.count());
    assert_eq!(back.overall.corrected_max_us(), a.overall.corrected_max_us());
    assert_eq!(label_counts(&back), label_counts(&a));
    assert_eq!(back.ensure, a.ensure);
    assert_eq!(back.shards, a.shards);

    // missing shards are reported, not hidden
    let mut m = back.clone();
    m.merge(&c).unwrap();
    assert_eq!(m.report().missing_shards, vec![2]);

    // the same shard twice
    let mut dup = a.clone();
    assert!(dup.merge(&a).unwrap_err().contains("more than once"));

    // different shard counts
    let other = result(&base, Some((1, 2))).await;
    let mut m2 = a.clone();
    assert!(m2.merge(&other).unwrap_err().contains("different shard counts"));

    // sharded + unsharded
    let full = result(&base, None).await;
    let mut m3 = a.clone();
    assert!(m3.merge(&full).unwrap_err().contains("sharded"));

    // different ensure settings
    let mut changed = c.clone();
    changed.ensure.max_error_rate = Some(99.0);
    let mut m4 = a.clone();
    assert!(m4.merge(&changed).unwrap_err().contains("ensure"));

    // bad files
    assert!(RunResult::from_json("not json").is_err());
    let mut v: serde_json::Value = serde_json::from_str(&a.to_json()).unwrap();
    v["format"] = "stressr-result/99".into();
    assert!(RunResult::from_json(&v.to_string()).unwrap_err().contains("unsupported result format"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn merged_verdict_uses_the_combined_data() {
    // Each shard alone passes a 60% error budget on its own? Not necessarily - the point is
    // the verdict is computed from the merged totals, not averaged per shard.
    let (base, _log) = server().await;
    let src = "config:\n  target: BASE\n  phases:\n    - duration: 1s\n      arrivalCount: 10\n  ensure:\n    maxErrorRate: 50\nscenarios:\n  - weight: 1\n    flow:\n      - get: { url: /boom }\n  - weight: 1\n    flow:\n      - get: { url: /ok }\n";
    let parsed = stressr_script::parse(&src.replace("BASE", &base)).unwrap();
    let mut parts = Vec::new();
    for k in 1..=2 {
        let opts = ScriptOptions { shard: Some(ShardInfo { index: k, count: 2 }), ..ScriptOptions::default() };
        parts.push(run_script_result(&parsed.script, opts).await.unwrap());
    }
    let mut merged = parts[0].clone();
    merged.merge(&parts[1]).unwrap();
    let total_failed: u64 = parts.iter().map(|p| p.failed).sum();
    assert_eq!(merged.failed, total_failed);
    let rep = merged.report();
    assert_eq!(rep.requests, 10);
    assert!((rep.error_rate_pct - 100.0 * total_failed as f64 / 10.0).abs() < 1e-9);
    assert_eq!(rep.passed(), rep.error_rate_pct <= 50.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_at_delays_the_run_and_rejects_the_past() {
    let (base, _log) = server().await;
    let parsed = stressr_script::parse(&MIXED.replace("BASE", &base)).unwrap();

    let target = SystemTime::now() + Duration::from_millis(1500);
    let began = Instant::now();
    let r = run_script_result(&parsed.script, ScriptOptions { start_at: Some(target), ..ScriptOptions::default() })
        .await
        .unwrap();
    assert!(began.elapsed() >= Duration::from_millis(1400), "started too early: {:?}", began.elapsed());
    let want_ms = target.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as u64;
    assert!(r.start_unix_ms.unwrap().abs_diff(want_ms) < 100);
    // the wait is not part of the measured run
    assert!(r.wall_seconds < 3.0, "{}", r.wall_seconds);

    // a start time well in the past is an error; one a moment ago just starts now
    let long_ago = SystemTime::now() - Duration::from_secs(60);
    let err = run_script_result(&parsed.script, ScriptOptions { start_at: Some(long_ago), ..ScriptOptions::default() })
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("in the past"), "{err}");
    let just_now = SystemTime::now() - Duration::from_secs(1);
    run_script_result(&parsed.script, ScriptOptions { start_at: Some(just_now), ..ScriptOptions::default() })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_shard_is_rejected() {
    let parsed = stressr_script::parse(&MIXED.replace("BASE", "http://127.0.0.1:1")).unwrap();
    for (index, count) in [(0, 2), (3, 2), (1, 0)] {
        let opts = ScriptOptions { shard: Some(ShardInfo { index, count }), ..ScriptOptions::default() };
        let err = run_script_result(&parsed.script, opts).await.err().unwrap();
        assert!(err.to_string().contains("invalid shard"), "{err}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn progress_callback_reports_a_live_run() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use stressr_engine::scenario::Progress;

    let (base, _log) = server().await;
    let src = "config:\n  target: BASE\n  phases:\n    - duration: 3s\n      arrivalRate: 50\nscenarios:\n  - flow:\n      - get: { url: /x }\n      - think: 0.05\n".replace("BASE", &base);
    let parsed = stressr_script::parse(&src).unwrap();

    let seen: Arc<Mutex<Vec<Progress>>> = Arc::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let (s2, c2) = (seen.clone(), calls.clone());
    let opts = ScriptOptions {
        progress: Some(Arc::new(move |p: &Progress| {
            c2.fetch_add(1, Ordering::Relaxed);
            s2.lock().unwrap().push(p.clone());
        })),
        ..ScriptOptions::default()
    };
    let rep = run_script(&parsed.script, opts).await.unwrap();
    assert_eq!(rep.requests, 150);

    let seen = seen.lock().unwrap();
    assert!(seen.len() >= 2, "expected about 3 ticks, got {}", seen.len());
    assert_eq!(seen.len(), calls.load(Ordering::Relaxed));
    // cumulative counters never go backwards and stay within the plan
    for w in seen.windows(2) {
        assert!(w[1].requests >= w[0].requests && w[1].elapsed > w[0].elapsed);
    }
    let last = seen.last().unwrap();
    assert!(last.requests > 0 && last.requests <= 150);
    assert_eq!(last.arrivals_planned, 150);
    assert!(last.arrivals_started <= 150);
    assert_eq!(last.failed, 0);
    assert!(last.p99_ms.is_some_and(|v| v > 0.0 && v < 5000.0));
    assert!(seen.iter().any(|p| p.rps > 10.0), "no tick saw a plausible request rate");
}
