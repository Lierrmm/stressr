//! HTTP routing, authentication and JSON responses.

use std::convert::Infallible;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::{HeaderMap, AUTHORIZATION, CONTENT_TYPE};
use hyper::{Method, Request, Response};
use serde_json::{json, Value};
use stressr_engine::compare::{compare, Limits};

use crate::jsonout;
use crate::runs::{err, start_run, stop_run, validate_source, ApiError};
use crate::store::{now_ms, valid_id, valid_name, Schedule};
use crate::App;

const MAX_BODY: usize = 1024 * 1024;
const PAGE: &str = include_str!("dashboard.html");

enum Out {
    Json(u16, Value),
    Raw(String),
}

fn respond(status: u16, ctype: &str, body: String, page: bool) -> Response<Full<Bytes>> {
    let mut b = Response::builder()
        .status(status)
        .header(CONTENT_TYPE, ctype)
        .header("X-Content-Type-Options", "nosniff")
        .header("Referrer-Policy", "no-referrer")
        .header("X-Frame-Options", "DENY");
    b = if page {
        b.header(
            "Content-Security-Policy",
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'",
        )
    } else {
        b.header("Cache-Control", "no-store")
    };
    b.body(Full::new(Bytes::from(body))).expect("valid response")
}

fn json_resp(status: u16, v: Value) -> Response<Full<Bytes>> {
    respond(status, "application/json", v.to_string(), false)
}

/// Compares in time that does not depend on where the strings first differ.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= (*a.get(i).unwrap_or(&0) ^ *b.get(i).unwrap_or(&0)) as usize;
    }
    diff == 0
}

fn authorized(app: &App, headers: &HeaderMap) -> bool {
    let Some(token) = &app.opts.token else { return true };
    let given = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .or_else(|| headers.get("x-stressr-token").and_then(|v| v.to_str().ok()));
    given.is_some_and(|g| same_secret(g.as_bytes(), token.as_bytes()))
}

pub async fn handle(app: Arc<App>, req: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();

    if method == Method::GET && (path == "/" || path == "/index.html") {
        return Ok(respond(200, "text/html; charset=utf-8", PAGE.to_string(), true));
    }
    if method == Method::GET && path == "/api/health" {
        let active = app.active.lock().unwrap().len();
        return Ok(json_resp(
            200,
            json!({"name": "stressr", "version": env!("CARGO_PKG_VERSION"), "auth": app.opts.token.is_some(), "active_runs": active}),
        ));
    }
    if !path.starts_with("/api/") {
        return Ok(json_resp(404, json!({"error": "not found"})));
    }
    if !authorized(&app, req.headers()) {
        return Ok(json_resp(401, json!({"error": "missing or wrong token"})));
    }
    let body = match Limited::new(req.into_body(), MAX_BODY).collect().await {
        Ok(b) => b.to_bytes(),
        Err(_) => return Ok(json_resp(413, json!({"error": "request body too large (limit 1 MiB)"}))),
    };
    let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
    Ok(match route(&app, &method, &segs, &query, &body) {
        Ok(Out::Json(s, v)) => json_resp(s, v),
        Ok(Out::Raw(s)) => respond(200, "application/json", s, false),
        Err(e) => json_resp(e.status, json!({"error": e.msg})),
    })
}

fn param(query: &str, key: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == key).map(|(_, v)| v.into_owned())
}

fn param_f64(query: &str, key: &str) -> Result<Option<f64>, ApiError> {
    match param(query, key) {
        None => Ok(None),
        Some(v) => v
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map(Some)
            .ok_or_else(|| err(400, format!("`{key}` must be a number of zero or more"))),
    }
}

fn json_body(body: &[u8]) -> Result<Value, ApiError> {
    serde_json::from_slice(body).map_err(|e| err(400, format!("body is not valid JSON: {e}")))
}

fn text_body(body: &[u8]) -> Result<&str, ApiError> {
    std::str::from_utf8(body).map_err(|_| err(400, "body must be UTF-8 text"))
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string).filter(|s| !s.is_empty())
}

/// "90s", "15m", "6h", "2d".
fn parse_every(s: &str) -> Result<u64, ApiError> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = num.parse().map_err(|_| err(400, "`every` must look like 90s, 15m, 6h or 2d"))?;
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        "d" => n * 86400,
        _ => return Err(err(400, "`every` must look like 90s, 15m, 6h or 2d")),
    };
    if secs < 60 {
        return Err(err(400, "a schedule must be at least 1 minute apart"));
    }
    if secs > 30 * 86400 {
        return Err(err(400, "a schedule can be at most 30 days apart"));
    }
    Ok(secs)
}

fn scenario_info(app: &App, name: &str) -> Value {
    let base = json!({"name": name});
    let Some(src) = app.store.read_scenario(name) else { return base };
    match validate_source(app, &src, None) {
        Ok((s, warnings)) => json!({
            "name": name, "valid": true, "target": s.config.target,
            "duration_secs": s.total_duration().as_secs_f64(), "warnings": warnings,
        }),
        Err(e) => json!({"name": name, "valid": false, "error": e}),
    }
}

fn route(app: &Arc<App>, method: &Method, segs: &[&str], query: &str, body: &[u8]) -> Result<Out, ApiError> {
    let ok = |v: Value| Ok(Out::Json(200, v));
    match (method, segs) {
        // ----- scenarios
        (&Method::GET, ["api", "scenarios"]) => {
            let baselines = app.store.baselines();
            let runs = app.store.list_runs();
            let list: Vec<Value> = app
                .store
                .list_scenarios()
                .iter()
                .map(|n| {
                    let mut v = scenario_info(app, n);
                    v["baseline"] = json!(baselines.get(n));
                    v["last_run"] = json!(runs.iter().find(|r| &r.scenario == n));
                    v
                })
                .collect();
            ok(json!({ "scenarios": list }))
        }
        (&Method::GET, ["api", "scenarios", name]) => {
            let yaml = app.store.read_scenario(name).ok_or_else(|| err(404, "no such scenario"))?;
            let mut v = scenario_info(app, name);
            v["yaml"] = json!(yaml);
            v["baseline"] = json!(app.store.baselines().get(*name));
            v["schedules"] =
                json!(app.store.schedules().into_iter().filter(|s| s.scenario == *name).collect::<Vec<_>>());
            ok(v)
        }
        (&Method::PUT, ["api", "scenarios", name]) => {
            if !valid_name(name) {
                return Err(err(400, "names may use letters, digits, `.`, `_` and `-` (up to 64)"));
            }
            let src = text_body(body)?;
            validate_source(app, src, None).map_err(|e| err(400, e))?;
            app.store.write_scenario(name, src).map_err(|e| err(500, e))?;
            ok(scenario_info(app, name))
        }
        (&Method::POST, ["api", "validate"]) => {
            let src = text_body(body)?;
            let (s, warnings) = validate_source(app, src, None).map_err(|e| err(400, e))?;
            ok(json!({
                "valid": true, "target": s.config.target,
                "duration_secs": s.total_duration().as_secs_f64(), "warnings": warnings,
            }))
        }
        (&Method::DELETE, ["api", "scenarios", name]) => {
            let _g = app.files.lock().unwrap();
            if !app.store.delete_scenario(name) {
                return Err(err(404, "no such scenario"));
            }
            let mut b = app.store.baselines();
            if b.remove(*name).is_some() {
                let _ = app.store.save_baselines(&b);
            }
            let rest: Vec<Schedule> = app.store.schedules().into_iter().filter(|s| s.scenario != *name).collect();
            let _ = app.store.save_schedules(&rest);
            ok(json!({"deleted": name}))
        }
        (&Method::PUT, ["api", "scenarios", name, "baseline"]) => {
            let v = json_body(body)?;
            let id = str_field(&v, "run").ok_or_else(|| err(400, "send {\"run\": \"<id>\"}"))?;
            let meta = app.store.load_meta(&id).ok_or_else(|| err(404, "no such run"))?;
            if meta.scenario != *name || meta.state != "done" {
                return Err(err(400, "the baseline must be a finished run of this scenario"));
            }
            let _g = app.files.lock().unwrap();
            let mut b = app.store.baselines();
            b.insert(name.to_string(), id.clone());
            app.store.save_baselines(&b).map_err(|e| err(500, e))?;
            ok(json!({"scenario": name, "baseline": id}))
        }

        // ----- runs
        (&Method::POST, ["api", "runs"]) => {
            let v = json_body(body)?;
            let scenario = str_field(&v, "scenario").ok_or_else(|| err(400, "send {\"scenario\": \"<name>\"}"))?;
            let id = start_run(app, &scenario, str_field(&v, "environment"), str_field(&v, "target"), "manual")?;
            Ok(Out::Json(201, json!({"id": id})))
        }
        (&Method::GET, ["api", "runs"]) => {
            let scenario = param(query, "scenario");
            let limit = param(query, "limit").and_then(|l| l.parse::<usize>().ok()).unwrap_or(100).clamp(1, 1000);
            let mut list: Vec<Value> = app
                .active
                .lock()
                .unwrap()
                .values()
                .filter(|a| scenario.as_ref().is_none_or(|s| &a.meta.scenario == s))
                .map(|a| json!(a.meta))
                .collect();
            list.sort_by(|a, b| b["id"].as_str().cmp(&a["id"].as_str()));
            list.extend(
                app.store
                    .list_runs()
                    .into_iter()
                    .filter(|m| scenario.as_ref().is_none_or(|s| &m.scenario == s))
                    .map(|m| json!(m)),
            );
            list.truncate(limit);
            ok(json!({ "runs": list }))
        }
        (&Method::GET, ["api", "runs", id]) => {
            if !valid_id(id) {
                return Err(err(400, "invalid run id"));
            }
            if let Some(a) = app.active.lock().unwrap().get(*id) {
                let l = a.live.lock().unwrap();
                let progress = l.progress.as_ref().map(|p| {
                    json!({
                        "elapsed": p.elapsed.as_secs_f64(), "planned": p.planned.as_secs_f64(),
                        "arrivals_started": p.arrivals_started, "arrivals_planned": p.arrivals_planned,
                        "requests": p.requests, "failed": p.failed, "rps": p.rps,
                        "p99_ms": p.p99_ms, "in_flight": p.in_flight,
                    })
                });
                return ok(json!({"meta": a.meta, "live": {"progress": progress, "samples": l.samples}}));
            }
            let meta = app.store.load_meta(id).ok_or_else(|| err(404, "no such run"))?;
            let is_baseline = app.store.baselines().get(&meta.scenario).is_some_and(|b| b == id);
            match app.store.load_run(id) {
                Some(saved) => ok(json!({
                    "meta": meta, "is_baseline": is_baseline,
                    "report": jsonout::report(&saved.result.report()), "samples": saved.samples,
                })),
                None => ok(json!({"meta": meta, "is_baseline": is_baseline})),
            }
        }
        (&Method::GET, ["api", "runs", id, "result"]) => {
            let saved = app.store.load_run(id).ok_or_else(|| err(404, "no such run, or it has no result"))?;
            Ok(Out::Raw(saved.result.to_json()))
        }
        (&Method::POST, ["api", "runs", id, "stop"]) => {
            stop_run(app, id)?;
            Ok(Out::Json(202, json!({"stopping": id})))
        }
        (&Method::DELETE, ["api", "runs", id]) => {
            if !valid_id(id) {
                return Err(err(400, "invalid run id"));
            }
            if app.active.lock().unwrap().contains_key(*id) {
                return Err(err(409, "stop the run before deleting it"));
            }
            let meta = app.store.load_meta(id).ok_or_else(|| err(404, "no such run"))?;
            let _g = app.files.lock().unwrap();
            let mut b = app.store.baselines();
            if b.get(&meta.scenario).is_some_and(|x| x == id) {
                b.remove(&meta.scenario);
                let _ = app.store.save_baselines(&b);
            }
            app.store.delete_run(id);
            ok(json!({"deleted": id}))
        }

        // ----- compare
        (&Method::GET, ["api", "compare"]) => {
            let run_id = param(query, "run").ok_or_else(|| err(400, "give ?run=<id>"))?;
            let run = app.store.load_run(&run_id).ok_or_else(|| err(404, "no such run, or it has no result"))?;
            let base_id = match param(query, "base") {
                Some(b) => b,
                None => app.store.baselines().get(&run.meta.scenario).cloned().ok_or_else(|| {
                    err(400, format!("`{}` has no baseline; give ?base=<id> or set one", run.meta.scenario))
                })?,
            };
            let base = app.store.load_run(&base_id).ok_or_else(|| err(404, "the base run was not found"))?;
            let limits = Limits {
                max_p99_pct: param_f64(query, "max_p99_pct")?,
                max_p50_pct: param_f64(query, "max_p50_pct")?,
                max_error_pts: param_f64(query, "max_error_pts")?,
                max_throughput_drop_pct: param_f64(query, "max_throughput_drop_pct")?,
            };
            let c = compare(&base.result.report(), &run.result.report(), &limits);
            let mut v = jsonout::comparison(&c);
            v["base"] = json!(base.meta);
            v["run"] = json!(run.meta);
            ok(v)
        }

        // ----- schedules
        (&Method::GET, ["api", "schedules"]) => ok(json!({ "schedules": app.store.schedules() })),
        (&Method::POST, ["api", "schedules"]) => {
            let v = json_body(body)?;
            let scenario = str_field(&v, "scenario")
                .ok_or_else(|| err(400, "send {\"scenario\": \"<name>\", \"every\": \"6h\"}"))?;
            let every =
                parse_every(&str_field(&v, "every").ok_or_else(|| err(400, "`every` is required, e.g. \"6h\""))?)?;
            if app.store.read_scenario(&scenario).is_none() {
                return Err(err(404, format!("no scenario named `{scenario}`")));
            }
            let _g = app.files.lock().unwrap();
            let mut all = app.store.schedules();
            let now = now_ms();
            let s = Schedule {
                id: now.to_string(),
                scenario,
                environment: str_field(&v, "environment"),
                every_secs: every,
                last_run_unix_ms: now,
            };
            all.push(s.clone());
            app.store.save_schedules(&all).map_err(|e| err(500, e))?;
            Ok(Out::Json(201, json!(s)))
        }
        (&Method::DELETE, ["api", "schedules", id]) => {
            let _g = app.files.lock().unwrap();
            let mut all = app.store.schedules();
            let before = all.len();
            all.retain(|s| s.id != *id);
            if all.len() == before {
                return Err(err(404, "no such schedule"));
            }
            app.store.save_schedules(&all).map_err(|e| err(500, e))?;
            ok(json!({"deleted": id}))
        }

        _ => Err(err(404, "no such endpoint")),
    }
}
