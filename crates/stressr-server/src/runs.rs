//! Starting, tracking and scheduling runs.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use stressr_engine::scenario::{Progress, ProgressFn, ScriptOptions};
use stressr_script::{Body, FormPart, Script, Step};

use crate::store::{now_ms, valid_name, Meta, Sample, Saved};
use crate::{Active, App};

pub struct ApiError {
    pub status: u16,
    pub msg: String,
}

pub fn err(status: u16, msg: impl Into<String>) -> ApiError {
    ApiError { status, msg: msg.into() }
}

#[derive(Default)]
pub struct Live {
    pub progress: Option<Progress>,
    pub samples: Vec<Sample>,
}

/// True when `host` is allowed by the list (exact, or `*.suffix`). An empty list allows everything.
pub fn host_allowed(allow: &[String], host: &str) -> bool {
    if allow.is_empty() {
        return true;
    }
    let host = host.to_ascii_lowercase();
    allow.iter().any(|a| {
        let a = a.to_ascii_lowercase();
        match a.strip_prefix("*.") {
            Some(suffix) => host.ends_with(&format!(".{suffix}")),
            None => host == a,
        }
    })
}

fn host_of(url: &str) -> Result<String, String> {
    let u = url::Url::parse(url).map_err(|e| format!("`{url}` is not a valid URL: {e}"))?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err(format!("`{url}` must start with http:// or https://"));
    }
    u.host_str().map(str::to_string).ok_or_else(|| format!("`{url}` has no host"))
}

fn check_steps(steps: &[Step], allow: &[String]) -> Result<(), String> {
    for s in steps {
        match s {
            Step::Request(r) => {
                if matches!(&r.body, Body::Multipart(parts) if parts.values().any(|p| matches!(p, FormPart::File(_)))) {
                    return Err("file uploads are not allowed in server scenarios (they read the server's disk)".into());
                }
                if allow.is_empty() {
                    continue;
                }
                if r.url.starts_with('/') {
                    continue;
                }
                if !(r.url.starts_with("http://") || r.url.starts_with("https://")) {
                    return Err(format!(
                        "request url `{}` cannot be checked against the allowed hosts; start it with / or a fixed https:// address",
                        r.url
                    ));
                }
                let host = host_of(&r.url)?;
                if !host_allowed(allow, &host) {
                    return Err(format!("request to `{host}` is not an allowed target"));
                }
            }
            Step::Loop { steps, .. } => check_steps(steps, allow)?,
            _ => {}
        }
    }
    Ok(())
}

/// Parses a scenario and refuses anything the server does not allow. Returns the script and any warnings.
pub fn validate_source(app: &App, src: &str, environment: Option<&str>) -> Result<(Script, Vec<String>), String> {
    let parsed = stressr_script::parse_with_environment(src, environment).map_err(|e| e.to_string())?;
    let script = parsed.script;
    if script.config.hooks.is_some() {
        return Err("`hooks` are not allowed in server scenarios (they run code and read files on the server)".into());
    }
    if script.config.payload.is_some() {
        return Err("`payload` files are not allowed in server scenarios (they read the server's disk)".into());
    }
    let host = host_of(&script.config.target)?;
    if !host_allowed(&app.opts.allow_targets, &host) {
        return Err(format!("`{host}` is not an allowed target for this server"));
    }
    for sc in &script.scenarios {
        check_steps(&sc.flow, &app.opts.allow_targets)?;
    }
    Ok((script, parsed.warnings))
}

pub fn start_run(
    app: &Arc<App>,
    scenario: &str,
    environment: Option<String>,
    target: Option<String>,
    trigger: &str,
) -> Result<String, ApiError> {
    if !valid_name(scenario) {
        return Err(err(400, "invalid scenario name"));
    }
    let src = app.store.read_scenario(scenario).ok_or_else(|| err(404, format!("no scenario named `{scenario}`")))?;
    let (script, _) = validate_source(app, &src, environment.as_deref()).map_err(|e| err(400, e))?;
    if let Some(t) = &target {
        let host = host_of(t).map_err(|e| err(400, e))?;
        if !host_allowed(&app.opts.allow_targets, &host) {
            return Err(err(400, format!("`{host}` is not an allowed target for this server")));
        }
    }

    let mut active = app.active.lock().unwrap();
    if active.len() >= app.opts.max_concurrent {
        return Err(err(
            409,
            format!(
                "{} run(s) already in progress (limit {}). Wait for it to finish or stop it.",
                active.len(),
                app.opts.max_concurrent
            ),
        ));
    }
    let mut n = now_ms();
    while active.contains_key(&n.to_string()) || app.store.run_exists(&n.to_string()) {
        n += 1;
    }
    let id = n.to_string();
    let mut meta = Meta::new(&id, scenario, trigger);
    meta.environment = environment.clone();
    meta.target = target.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let live = Arc::new(Mutex::new(Live::default()));
    active.insert(id.clone(), Active { meta: meta.clone(), cancel: cancel.clone(), live: live.clone() });
    drop(active);

    let app2 = app.clone();
    let spawned = std::thread::Builder::new().name(format!("run-{id}")).spawn(move || {
        let outcome =
            std::panic::catch_unwind(AssertUnwindSafe(|| execute(&app2, script, target, cancel, live.clone())))
                .unwrap_or_else(|_| Err("internal error while running the scenario".to_string()));
        finish(&app2, meta, live, outcome);
    });
    if let Err(e) = spawned {
        app.active.lock().unwrap().remove(&id);
        return Err(err(500, format!("cannot start a run thread: {e}")));
    }
    Ok(id)
}

fn execute(
    app: &App,
    script: Script,
    target: Option<String>,
    cancel: Arc<AtomicBool>,
    live: Arc<Mutex<Live>>,
) -> Result<stressr_engine::result::RunResult, String> {
    let progress: ProgressFn = Arc::new(move |p: &Progress| {
        let mut l = live.lock().unwrap();
        l.samples.push(Sample {
            t: p.elapsed.as_secs_f64(),
            rps: p.rps,
            p99_ms: p.p99_ms.unwrap_or(0.0),
            in_flight: p.in_flight,
            requests: p.requests,
            failed: p.failed,
        });
        l.progress = Some(p.clone());
    });
    let opts = ScriptOptions {
        base_dir: app.store.scenarios_dir(),
        target,
        progress: Some(progress),
        cancel: Some(cancel),
        ..ScriptOptions::default()
    };
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|e| e.to_string())?;
    rt.block_on(stressr_engine::scenario::run_script_result(&script, opts)).map_err(|e| e.to_string())
}

fn finish(
    app: &Arc<App>,
    mut meta: Meta,
    live: Arc<Mutex<Live>>,
    outcome: Result<stressr_engine::result::RunResult, String>,
) {
    let samples = std::mem::take(&mut live.lock().unwrap().samples);
    match outcome {
        Ok(result) => {
            let r = result.report();
            meta.state = "done".into();
            meta.has_checks = !r.checks.is_empty();
            meta.passed = meta.has_checks.then(|| r.passed());
            meta.stopped_early = r.stopped_early;
            meta.wall_secs = r.wall.as_secs_f64();
            meta.requests = r.requests;
            meta.rps = r.overall.rps;
            meta.p50_us = r.overall.corrected.p50_us;
            meta.p99_us = r.overall.corrected.p99_us;
            meta.error_pct = r.error_rate_pct;
            if let Err(e) = app.store.save_run(&Saved { meta: meta.clone(), samples, result }) {
                eprintln!("could not save run {}: {e}", meta.id);
            }
        }
        Err(e) => {
            meta.state = "error".into();
            meta.error = Some(e);
            if let Err(e) = app.store.save_meta(&meta) {
                eprintln!("could not save run {}: {e}", meta.id);
            }
        }
    }
    app.active.lock().unwrap().remove(&meta.id);
    prune(app);
}

/// Removes the oldest finished runs beyond `keep_runs`, never a baseline.
fn prune(app: &App) {
    let keep: Vec<String> = app.store.baselines().into_values().collect();
    let runs = app.store.list_runs();
    for m in runs.iter().skip(app.opts.keep_runs) {
        if !keep.contains(&m.id) {
            app.store.delete_run(&m.id);
        }
    }
}

pub fn stop_run(app: &App, id: &str) -> Result<(), ApiError> {
    match app.active.lock().unwrap().get(id) {
        Some(a) => {
            a.cancel.store(true, Ordering::Relaxed);
            Ok(())
        }
        None => Err(err(404, "that run is not in progress")),
    }
}

/// Starts runs for schedules that are due. Checks every few seconds.
pub fn spawn_scheduler(app: Arc<App>) {
    std::thread::Builder::new()
        .name("scheduler".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            tick(&app);
        })
        .ok();
}

fn tick(app: &Arc<App>) {
    let _guard = app.files.lock().unwrap();
    let mut schedules = app.store.schedules();
    let now = now_ms();
    let mut changed = false;
    for s in schedules.iter_mut() {
        if now < s.last_run_unix_ms + s.every_secs * 1000 {
            continue;
        }
        // A slot that finds the server busy is skipped, not queued.
        s.last_run_unix_ms = now;
        changed = true;
        match start_run(app, &s.scenario, s.environment.clone(), None, "schedule") {
            Ok(id) => eprintln!("schedule {}: started run {id}", s.id),
            Err(e) => eprintln!("schedule {}: skipped ({})", s.id, e.msg),
        }
    }
    if changed {
        let _ = app.store.save_schedules(&schedules);
    }
}
