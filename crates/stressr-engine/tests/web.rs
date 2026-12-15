//! Cookies, redirects and HTTP/2 options, against an in-process server.

use bytes::Bytes;
use http_body_util::Full;
use hyper::{server::conn::http1, service::service_fn, Request, Response};
use hyper_util::rt::TokioIo;
use std::convert::Infallible;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use stressr_engine::scenario::{run_script, ScriptOptions, ScriptReport};
use tokio::net::TcpListener;

type Log = Arc<Mutex<Vec<String>>>;

/// Log lines look like `METHOD /path cookie=<value|-> auth=<value|->`.
async fn server(other: Option<String>) -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log: Log = Arc::default();
    let l2 = log.clone();
    let counter = Arc::new(AtomicU64::new(0));
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (log, counter, other) = (l2.clone(), counter.clone(), other.clone());
            tokio::spawn(async move {
                let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let (log, counter, other) = (log.clone(), counter.clone(), other.clone());
                    async move {
                        let h = |n: &str| req.headers().get(n).and_then(|v| v.to_str().ok()).unwrap_or("-").to_string();
                        let (cookie, auth) = (h("cookie"), h("authorization"));
                        let path = req.uri().path().to_string();
                        log.lock().unwrap().push(format!("{} {} cookie={} auth={}", req.method(), path, cookie, auth));
                        let mut b = Response::builder();
                        let status = match path.as_str() {
                            "/login" => {
                                let n = counter.fetch_add(1, Ordering::Relaxed);
                                b = b.header("set-cookie", format!("sid=u{n}; Path=/; HttpOnly"));
                                200
                            }
                            "/me" => {
                                if cookie.contains("sid=") || cookie.contains("token=") {
                                    200
                                } else {
                                    401
                                }
                            }
                            "/old" => {
                                b = b.header("location", "/new");
                                302
                            }
                            "/loop" => {
                                b = b.header("location", "/loop");
                                302
                            }
                            "/post303" => {
                                b = b.header("location", "/new");
                                303
                            }
                            "/post307" => {
                                b = b.header("location", "/echo");
                                307
                            }
                            "/xo" => {
                                b = b.header("location", format!("{}/landed", other.clone().unwrap()));
                                302
                            }
                            _ => 200,
                        };
                        Ok::<_, Infallible>(b.status(status).body(Full::new(Bytes::from("{}"))).unwrap())
                    }
                });
                let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), svc).await;
            });
        }
    });
    (format!("http://{addr}"), log)
}

async fn run(config_extra: &str, flow: &str, base: &str) -> ScriptReport {
    let src = format!(
        "config:\n  target: {base}\n  phases:\n    - duration: 1s\n      arrivalCount: 20\n{config_extra}scenarios:\n  - flow:\n{flow}"
    );
    let parsed = stressr_script::parse(&src).unwrap_or_else(|e| panic!("{e}"));
    run_script(&parsed.script, ScriptOptions::default()).await.unwrap()
}

fn lines(log: &Log, prefix: &str) -> Vec<String> {
    log.lock().unwrap().iter().filter(|l| l.starts_with(prefix)).cloned().collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cookies_are_kept_per_virtual_user() {
    let (base, log) = server(None).await;
    let rep =
        run("", "      - get: { url: /login }\n      - get: { url: /me }\n      - get: { url: /me }\n", &base).await;
    assert_eq!((rep.requests, rep.failed_requests), (60, 0));
    let me = lines(&log, "GET /me");
    assert_eq!(me.len(), 40);
    assert!(me.iter().all(|l| l.contains("cookie=sid=u")), "{me:?}");
    // each of the 20 users got its own session id, and used only its own
    let mut ids: Vec<_> = me.iter().map(|l| l.split("cookie=").nth(1).unwrap().split(' ').next().unwrap()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 20);

    // a user that never logged in carries nothing, even though others did
    let rep = run("", "      - get: { url: /me }\n", &base).await;
    assert_eq!(rep.failed_requests, 20);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cookies_can_be_turned_off() {
    let (base, _log) = server(None).await;
    let rep =
        run("  http:\n    cookies: false\n", "      - get: { url: /login }\n      - get: { url: /me }\n", &base).await;
    assert_eq!(rep.failed_requests, 20, "the /me calls get 401 without a jar");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn script_cookies_are_sent_with_the_request() {
    let (base, log) = server(None).await;
    let rep = run(
        "",
        "      - get:\n          url: /me\n          cookie: { token: abc }\n      - get: { url: /me }\n",
        &base,
    )
    .await;
    assert_eq!(rep.failed_requests, 0, "the cookie stays in the jar for the next call");
    assert!(lines(&log, "GET /me").iter().all(|l| l.contains("token=abc")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn redirects_are_followed_and_count_as_one_request() {
    let (base, log) = server(None).await;
    let rep = run("", "      - get: { url: /old }\n", &base).await;
    assert_eq!((rep.requests, rep.failed_requests), (20, 0));
    assert_eq!(lines(&log, "GET /old").len(), 20);
    assert_eq!(lines(&log, "GET /new").len(), 20);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn redirects_can_be_switched_off_per_request_or_globally() {
    let (base, log) = server(None).await;
    let rep = run("", "      - get: { url: /old, followRedirect: false }\n", &base).await;
    assert_eq!((rep.requests, rep.failed_requests), (20, 0), "a 302 is not a failure");
    assert!(lines(&log, "GET /new").is_empty());

    let rep = run("  http:\n    followRedirect: false\n", "      - get: { url: /old }\n", &base).await;
    assert_eq!(rep.requests, 20);
    assert!(lines(&log, "GET /new").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn redirect_loops_stop_at_the_limit() {
    let (base, log) = server(None).await;
    let rep =
        run("  http:\n    maxRedirects: 3\n", "      - get: { url: /loop }\n      - get: { url: /never }\n", &base)
            .await;
    assert_eq!((rep.requests, rep.failed_requests, rep.vus_aborted), (20, 20, 20));
    assert_eq!(lines(&log, "GET /loop").len(), 20 * 4, "first request plus 3 hops");
    assert!(lines(&log, "GET /never").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn method_changes_follow_browser_rules() {
    let (base, log) = server(None).await;
    run(
        "",
        "      - post: { url: /post303, json: { a: 1 } }\n      - post: { url: /post307, json: { a: 1 } }\n",
        &base,
    )
    .await;
    assert_eq!(lines(&log, "POST /post303").len(), 20);
    assert_eq!(lines(&log, "GET /new").len(), 20, "303 turns POST into GET");
    assert!(lines(&log, "POST /new").is_empty());
    assert_eq!(lines(&log, "POST /echo").len(), 20, "307 keeps the method");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn credentials_are_not_sent_to_another_origin() {
    let (other, other_log) = server(None).await;
    let (base, log) = server(Some(other)).await;
    run("", "      - get:\n          url: /xo\n          headers: { authorization: secret }\n", &base).await;
    assert!(lines(&log, "GET /xo").iter().all(|l| l.ends_with("auth=secret")));
    let landed = lines(&other_log, "GET /landed");
    assert_eq!(landed.len(), 20);
    assert!(landed.iter().all(|l| l.ends_with("auth=-")), "{landed:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http2_option_leaves_cleartext_http_alone() {
    let (base, _log) = server(None).await;
    let rep = run("  http:\n    http2: true\n", "      - get: { url: /old }\n", &base).await;
    assert_eq!((rep.requests, rep.failed_requests), (20, 0));
}
