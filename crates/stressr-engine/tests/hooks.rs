//! JavaScript hooks, end to end against an in-process server.

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{server::conn::http1, service::service_fn, Request, Response};
use hyper_util::rt::TokioIo;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use stressr_engine::result::RunResult;
use stressr_engine::scenario::{run_script_result, RunError, ScriptOptions};
use tokio::net::TcpListener;

/// Log lines: `METHOD /path sig=<x-sig|-> auth=<x-token|-> body=<text>`
type Log = Arc<Mutex<Vec<String>>>;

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
                        let h = |n: &str| req.headers().get(n).and_then(|v| v.to_str().ok()).unwrap_or("-").to_string();
                        let (sig, tok) = (h("x-sig"), h("x-token"));
                        let (method, path) = (req.method().to_string(), req.uri().path().to_string());
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        log.lock().unwrap().push(format!(
                            "{method} {path} sig={sig} auth={tok} body={}",
                            String::from_utf8_lossy(&body)
                        ));
                        let (status, out) = match path.as_str() {
                            "/login" => (200, r#"{"token":"tok-123"}"#),
                            "/boom" => (503, "{}"),
                            _ => (200, "{}"),
                        };
                        Ok::<_, Infallible>(
                            Response::builder().status(status).body(Full::new(Bytes::from(out))).unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), svc).await;
            });
        }
    });
    (format!("http://{addr}"), log)
}

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("stressr-hooks-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

async fn run(base: &str, hooks_js: &str, scenarios: &str) -> Result<RunResult, RunError> {
    let dir = temp_dir(&format!("{:x}", hooks_js.len() * 31 + scenarios.len()));
    std::fs::write(dir.join("hooks.js"), hooks_js).unwrap();
    let src = format!(
        "config:\n  target: {base}\n  hooks: ./hooks.js\n  phases:\n    - duration: 1s\n      arrivalCount: 10\nscenarios:\n{scenarios}"
    );
    let parsed = stressr_script::parse(&src).unwrap_or_else(|e| panic!("{e}"));
    let out =
        run_script_result(&parsed.script, ScriptOptions { base_dir: dir.clone(), ..ScriptOptions::default() }).await;
    let _ = std::fs::remove_dir_all(dir);
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn before_hooks_can_sign_rewrite_and_replace_the_request() {
    use hmac::{Hmac, Mac};
    let (base, log) = server().await;
    let js = r#"
        export function sign(req, ctx) {
            const b = JSON.parse(req.body);
            b.user = ctx.vars.who || 'anon';
            req.body = JSON.stringify(b);
            req.headers['x-sig'] = stressr.hmacSha256Hex('secret', req.method + ' ' + req.body);
        }
        export function reroute(req) { return { ...req, url: '/rerouted' }; }
    "#;
    let flow = "  - flow:\n      - post:\n          url: /orders\n          json: { item: 7 }\n          before: sign\n      - get:\n          url: /original\n          before: [reroute]\n";
    let r = run(&base, js, flow).await.unwrap();
    assert_eq!((r.overall.count(), r.failed, r.hook_errors, r.vus_completed), (20, 0, 0, 10));

    let body = r#"{"item":7,"user":"anon"}"#;
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(b"secret").unwrap();
    mac.update(format!("POST {body}").as_bytes());
    let want: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();

    let log = log.lock().unwrap();
    let orders: Vec<_> = log.iter().filter(|l| l.starts_with("POST /orders")).collect();
    assert_eq!(orders.len(), 10);
    for l in &orders {
        assert!(l.contains(&format!("sig={want} ")) && l.ends_with(&format!("body={body}")), "{l}");
    }
    assert_eq!(log.iter().filter(|l| l.starts_with("GET /rerouted")).count(), 10);
    assert!(!log.iter().any(|l| l.starts_with("GET /original")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_hooks_set_variables_count_and_fail() {
    let (base, log) = server().await;
    let js = r#"
        export function keepToken(res, ctx) {
            ctx.vars.token = JSON.parse(res.body).token;
            ctx.count('logins');
            if (res.status !== 200) ctx.fail('unexpected ' + res.status);
        }
        export function watch(res, ctx) { if (res.status >= 500) ctx.fail('server said ' + res.status); ctx.count('bytes', res.body.length); }
        export function addToken(req, ctx) { req.headers['x-token'] = ctx.vars.token; }
    "#;
    let sc = "  - flow:\n      - post: { url: /login, after: keepToken }\n      - get: { url: /me, before: addToken }\n      - get: { url: /boom, after: watch }\n";
    let r = run(&base, js, sc).await.unwrap();
    assert_eq!(r.counters.get("logins"), Some(&10.0));
    assert_eq!(r.counters.get("bytes"), Some(&20.0), "two bytes of `{{}}` per user");
    assert_eq!(r.expect_failures, 10, "only /boom is flagged by the hook");
    assert!(log.lock().unwrap().iter().filter(|l| l.starts_with("GET /me")).all(|l| l.contains("auth=tok-123")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn call_steps_setup_and_teardown_share_the_users_variables() {
    let (base, log) = server().await;
    let js = r#"
        export function setup(ctx) { ctx.vars.n = '1'; }
        export function bump(ctx) { ctx.vars.n = String(Number(ctx.vars.n) + 1); }
        export function finish(ctx) { ctx.count('final_' + ctx.vars.n); }
        export async function later(ctx) { await Promise.resolve(); ctx.vars.n = ctx.vars.n + 'x'; }
    "#;
    let sc = "  - setup: setup\n    teardown: finish\n    flow:\n      - call: bump\n      - call: later\n      - get: { url: '/n/{{ n }}' }\n";
    let r = run(&base, js, sc).await.unwrap();
    assert_eq!((r.vus_completed, r.failed), (10, 0));
    assert_eq!(r.counters.get("final_2x"), Some(&10.0), "{:?}", r.counters);
    assert!(log.lock().unwrap().iter().all(|l| l.starts_with("GET /n/2x")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_throwing_hook_stops_the_user_and_is_counted() {
    let (base, log) = server().await;
    let js = "export function explode() { throw new Error('kaboom'); }\nexport function fine() {}\n";
    let sc = "  - flow:\n      - call: fine\n      - call: explode\n      - get: { url: /never }\n";
    let r = run(&base, js, sc).await.unwrap();
    assert_eq!((r.vus_aborted, r.vus_completed, r.hook_errors), (10, 0, 10));
    assert!(log.lock().unwrap().is_empty());

    // a throwing before-hook fails that request, and nothing is sent
    let sc = "  - flow:\n      - get: { url: /x, before: explode }\n";
    let r = run(&base, js, sc).await.unwrap();
    assert_eq!((r.failed, r.vus_aborted, r.hook_errors), (10, 10, 10));
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bad_request_left_by_a_hook_is_an_error_not_a_panic() {
    let (base, _log) = server().await;
    let js = "export function bad(req) { req.url = 'ftp://nope'; }\nexport function bad2(req) { req.body = {a: 1}; }\n";
    for hook in ["bad", "bad2"] {
        let sc = format!("  - flow:\n      - post: {{ url: /x, before: {hook}, body: hi }}\n");
        let r = run(&base, js, &sc).await.unwrap();
        assert_eq!((r.failed, r.hook_errors), (10, 10), "{hook}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn startup_problems_are_clear_errors() {
    let (base, _log) = server().await;
    let sc = "  - flow:\n      - call: nothere\n";
    let e = run(&base, "export function other() {}", sc).await.unwrap_err().to_string();
    assert!(e.contains("no exported function `nothere`"), "{e}");
    let e = run(&base, "export function (", sc).await.unwrap_err().to_string();
    assert!(e.contains("hooks.js"), "{e}");

    // missing file
    let src = format!("config:\n  target: {base}\n  hooks: ./absent.js\n  phases:\n    - duration: 1s\n      arrivalCount: 1\nscenarios:\n  - flow:\n      - call: x\n");
    let parsed = stressr_script::parse(&src).unwrap();
    let e =
        run_script_result(&parsed.script, ScriptOptions { base_dir: temp_dir("absent"), ..ScriptOptions::default() })
            .await
            .unwrap_err()
            .to_string();
    assert!(e.contains("cannot read hooks file"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn counters_add_up_when_results_are_merged() {
    let (base, _log) = server().await;
    let js = "export function c(ctx) { ctx.count('seen', 2); }\n";
    let sc = "  - flow:\n      - call: c\n";
    let a = run(&base, js, sc).await.unwrap();
    let mut b = run(&base, js, sc).await.unwrap();
    assert_eq!(a.counters["seen"], 20.0);
    b.shards.clear();
    let mut total = a.clone();
    total.merge(&b).unwrap();
    assert_eq!(total.counters["seen"], 40.0);
    let back = RunResult::from_json(&total.to_json()).unwrap();
    assert_eq!(back.counters["seen"], 40.0);
    assert_eq!(total.report().counters, vec![("seen".to_string(), 40.0)]);
}
