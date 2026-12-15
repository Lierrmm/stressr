//! Starts the real server on a random port and drives it over HTTP.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::{server::conn::http1, service::service_fn, Response};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use stressr_server::{bind, serve_on, Options};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A tiny target that answers 200 after an optional delay.
async fn target(delay_ms: u64) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let svc = service_fn(move |_| async move {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(b"ok"))))
                });
                let _ = http1::Builder::new().serve_connection(TokioIo::new(s), svc).await;
            });
        }
    });
    addr
}

struct Server {
    addr: SocketAddr,
    token: Option<String>,
    dir: std::path::PathBuf,
}

async fn start(token: Option<&str>, allow: Vec<String>, max_concurrent: usize) -> Server {
    let dir = std::env::temp_dir().join(format!("stressr-server-test-{}-{}", std::process::id(), rand_id()));
    let mut o = Options::new(dir.clone(), "127.0.0.1:0".parse().unwrap());
    o.token = token.map(str::to_string);
    o.allow_targets = allow;
    o.max_concurrent = max_concurrent;
    let (listener, app) = bind(o).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_on(listener, app));
    Server { addr, token: token.map(str::to_string), dir }
}

/// Unique per call. The clock alone is not enough: on Windows two tests starting in the same
/// instant can read the same time and would then share one data directory.
fn rand_id() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

impl Server {
    async fn call(&self, method: &str, path: &str, body: &str, auth: bool) -> (u16, String) {
        let mut s = TcpStream::connect(self.addr).await.unwrap();
        let mut head =
            format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
        if let (true, Some(t)) = (auth, &self.token) {
            head.push_str(&format!("Authorization: Bearer {t}\r\n"));
        }
        s.write_all(format!("{head}\r\n{body}").as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).await.unwrap();
        let text = String::from_utf8_lossy(&raw).to_string();
        let status = text.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (status, body)
    }

    async fn json(&self, method: &str, path: &str, body: &str) -> (u16, Value) {
        let (s, b) = self.call(method, path, body, true).await;
        (s, serde_json::from_str(&b).unwrap_or_else(|_| panic!("not json ({s}): {b}")))
    }

    async fn wait_done(&self, id: &str) -> Value {
        for _ in 0..120 {
            let (_, v) = self.json("GET", &format!("/api/runs/{id}"), "").await;
            if v["meta"]["state"] != "running" {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("run {id} did not finish");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn scenario(target: SocketAddr, secs: u32, p99_limit: u32) -> String {
    format!(
        "config:\n  target: http://{target}\n  phases:\n    - duration: {secs}s\n      arrivalRate: 20\n  ensure:\n    maxErrorRate: 5\n    thresholds:\n      - http.response_time.p99: {p99_limit}\nscenarios:\n  - flow:\n      - get: {{ url: /, name: home }}\n"
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_a_scenario_and_compares_it_with_a_baseline() {
    let t = target(0).await;
    let s = start(None, vec![], 1).await;

    let (st, v) = s.json("PUT", "/api/scenarios/home", &scenario(t, 2, 500)).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["valid"], true);

    let (_, list) = s.json("GET", "/api/scenarios", "").await;
    assert_eq!(list["scenarios"][0]["name"], "home");

    // first run becomes the baseline
    let (st, v) = s.json("POST", "/api/runs", &json!({"scenario": "home"}).to_string()).await;
    assert_eq!(st, 201, "{v}");
    let first = v["id"].as_str().unwrap().to_string();
    let done = s.wait_done(&first).await;
    assert_eq!(done["meta"]["state"], "done", "{done}");
    assert_eq!(done["meta"]["passed"], true);
    assert!(done["report"]["requests"].as_u64().unwrap() >= 30);
    assert_eq!(done["report"]["overall"]["status"]["200"], done["report"]["requests"]);
    assert!(!done["samples"].as_array().unwrap().is_empty());

    let (st, _) = s.json("PUT", "/api/scenarios/home/baseline", &json!({"run": first}).to_string()).await;
    assert_eq!(st, 200);

    // compare before a second run exists: against itself nothing is worse
    let (st, c) = s.json("GET", &format!("/api/compare?run={first}&max_p99_pct=20"), "").await;
    assert_eq!(st, 200, "{c}");
    assert_eq!(c["passed"], true);

    // the raw result is mergeable JSON
    let (_, raw) = s.call("GET", &format!("/api/runs/{first}/result"), "", true).await;
    assert!(stressr_engine::result::RunResult::from_json(&raw).is_ok());

    // run list and scenario filter
    let (_, runs) = s.json("GET", "/api/runs?scenario=home", "").await;
    assert_eq!(runs["runs"].as_array().unwrap().len(), 1);

    // deleting the baseline run clears the baseline
    let (st, _) = s.json("DELETE", &format!("/api/runs/{first}"), "").await;
    assert_eq!(st, 200);
    let (st, _) = s.json("GET", &format!("/api/compare?run={first}"), "").await;
    assert_eq!(st, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slower_run_breaches_the_limit() {
    let fast = target(0).await;
    let slow = target(120).await;
    let s = start(None, vec![], 1).await;
    s.json("PUT", "/api/scenarios/svc", &scenario(fast, 2, 5000)).await;
    let (_, a) = s.json("POST", "/api/runs", &json!({"scenario": "svc"}).to_string()).await;
    let a = a["id"].as_str().unwrap().to_string();
    s.wait_done(&a).await;

    // same scenario pointed at the slow target through the override
    let (st, b) =
        s.json("POST", "/api/runs", &json!({"scenario": "svc", "target": format!("http://{slow}")}).to_string()).await;
    assert_eq!(st, 201, "{b}");
    let b = b["id"].as_str().unwrap().to_string();
    s.wait_done(&b).await;

    let (st, c) = s.json("GET", &format!("/api/compare?base={a}&run={b}&max_p99_pct=50"), "").await;
    assert_eq!(st, 200, "{c}");
    assert_eq!(c["passed"], false, "{c}");
    assert!(c["breaches"][0].as_str().unwrap().contains("p99"), "{c}");
    let p99 = c["rows"].as_array().unwrap().iter().find(|r| r["name"] == "p99").unwrap();
    assert_eq!(p99["worse"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_one_run_at_a_time_and_a_run_can_be_stopped() {
    let t = target(0).await;
    let s = start(None, vec![], 1).await;
    s.json("PUT", "/api/scenarios/long", &scenario(t, 30, 5000)).await;
    let (st, a) = s.json("POST", "/api/runs", &json!({"scenario": "long"}).to_string()).await;
    assert_eq!(st, 201);
    let id = a["id"].as_str().unwrap().to_string();

    let (st, b) = s.json("POST", "/api/runs", &json!({"scenario": "long"}).to_string()).await;
    assert_eq!(st, 409, "{b}");
    assert!(b["error"].as_str().unwrap().contains("already in progress"));

    let (st, _) = s.json("DELETE", &format!("/api/runs/{id}"), "").await;
    assert_eq!(st, 409, "a running run cannot be deleted");

    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (_, live) = s.json("GET", &format!("/api/runs/{id}"), "").await;
    assert_eq!(live["meta"]["state"], "running");
    assert!(live["live"]["samples"].is_array());

    let (st, _) = s.json("POST", &format!("/api/runs/{id}/stop"), "").await;
    assert_eq!(st, 202);
    let done = s.wait_done(&id).await;
    assert_eq!(done["meta"]["state"], "done");
    assert_eq!(done["meta"]["stopped_early"], true);
    assert!(done["meta"]["wall_secs"].as_f64().unwrap() < 20.0);

    let (st, _) = s.json("POST", &format!("/api/runs/{id}/stop"), "").await;
    assert_eq!(st, 404, "a finished run cannot be stopped");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_token_is_required_for_the_api_but_not_the_page() {
    let s = start(Some("s3cret"), vec![], 1).await;
    let (st, _) = s.call("GET", "/api/scenarios", "", false).await;
    assert_eq!(st, 401);
    let (st, body) = s.call("GET", "/", "", false).await;
    assert_eq!(st, 200);
    assert!(body.contains("stressr"));
    let (st, h) = s.call("GET", "/api/health", "", false).await;
    assert_eq!(st, 200);
    assert!(h.contains("\"auth\":true"));
    let (st, _) = s.call("GET", "/api/scenarios", "", true).await;
    assert_eq!(st, 200);

    // a wrong token of the same length is refused too
    let mut tcp = TcpStream::connect(s.addr).await.unwrap();
    tcp.write_all(
        b"GET /api/scenarios HTTP/1.1\r\nHost: x\r\nConnection: close\r\nAuthorization: Bearer s3cretX\r\n\r\n",
    )
    .await
    .unwrap();
    let mut raw = String::new();
    tcp.read_to_string(&mut raw).await.unwrap();
    assert!(raw.starts_with("HTTP/1.1 401"), "{raw}");
}

#[tokio::test(flavor = "multi_thread")]
async fn it_will_not_listen_on_a_network_address_without_a_token() {
    let o = Options::new(std::env::temp_dir().join("stressr-never"), "0.0.0.0:0".parse().unwrap());
    let e = bind(o).await.err().expect("must refuse");
    assert!(e.contains("without a token"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn targets_outside_the_allow_list_are_refused() {
    let t = target(0).await;
    let s = start(None, vec!["allowed.example".into(), "*.corp.example".into()], 1).await;

    let (st, v) = s.json("PUT", "/api/scenarios/bad", &scenario(t, 2, 500)).await;
    assert_eq!(st, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("not an allowed target"), "{v}");

    let ok = "config:\n  target: https://api.corp.example\n  phases:\n    - duration: 1s\n      arrivalRate: 1\nscenarios:\n  - flow:\n      - get: { url: / }\n";
    let (st, v) = s.json("PUT", "/api/scenarios/good", ok).await;
    assert_eq!(st, 200, "{v}");

    // an absolute URL inside a step is checked as well
    let sneaky = ok.replace("url: /", "url: https://evil.example/x");
    let (st, v) = s.json("PUT", "/api/scenarios/sneaky", &sneaky).await;
    assert_eq!(st, 400, "{v}");

    // and so is a target override at run time
    let (st, v) =
        s.json("POST", "/api/runs", &json!({"scenario": "good", "target": "http://127.0.0.1:1"}).to_string()).await;
    assert_eq!(st, 400, "{v}");
}

#[tokio::test(flavor = "multi_thread")]
async fn scenarios_that_read_the_servers_disk_are_refused() {
    let s = start(None, vec![], 1).await;
    let base = "config:\n  target: http://127.0.0.1:9\n  HOOKS\n  phases:\n    - duration: 1s\n      arrivalRate: 1\nscenarios:\n  - flow:\n      - get: { url: / }\n";
    let (st, v) = s.json("PUT", "/api/scenarios/h", &base.replace("HOOKS", "hooks: ./x.js")).await;
    assert_eq!(st, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("hooks"), "{v}");

    // names cannot escape the folder
    let (st, _) = s.json("PUT", "/api/scenarios/..%2Fevil", "x").await;
    assert_eq!(st, 400);
    let (st, _) = s.json("GET", "/api/runs/..%2Fx", "").await;
    assert_eq!(st, 400);

    // a broken scenario is explained, not stored
    let (st, v) = s.json("PUT", "/api/scenarios/broken", "config: [").await;
    assert_eq!(st, 400);
    assert!(!v["error"].as_str().unwrap().is_empty());
    let (_, list) = s.json("GET", "/api/scenarios", "").await;
    assert!(list["scenarios"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn schedules_are_validated() {
    let t = target(0).await;
    let s = start(None, vec![], 1).await;
    s.json("PUT", "/api/scenarios/home", &scenario(t, 2, 500)).await;

    let (st, _) = s.json("POST", "/api/schedules", &json!({"scenario": "home", "every": "10s"}).to_string()).await;
    assert_eq!(st, 400, "under a minute is refused");
    let (st, _) = s.json("POST", "/api/schedules", &json!({"scenario": "nope", "every": "1h"}).to_string()).await;
    assert_eq!(st, 404);
    let (st, v) = s.json("POST", "/api/schedules", &json!({"scenario": "home", "every": "6h"}).to_string()).await;
    assert_eq!(st, 201, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    let (_, l) = s.json("GET", "/api/schedules", "").await;
    assert_eq!(l["schedules"].as_array().unwrap().len(), 1);
    let (st, _) = s.json("DELETE", &format!("/api/schedules/{id}"), "").await;
    assert_eq!(st, 200);
}
