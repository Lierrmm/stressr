//! Scenario execution: turns a parsed [`Script`] into virtual users.
//!
//! Each *arrival* starts one virtual user (VU) at its scheduled time. A VU runs
//! its scenario's flow step by step. Latency accounting stays coordinated-
//! omission safe inside flows: every request has a "ready" time (the arrival
//! time for the first request, the end of the previous response plus think time
//! after that), and `corrected` latency is measured from it, so waiting for a
//! free in-flight slot is charged to the request.
//!
//! Semantics worth knowing:
//! * A request is **failed** if it errors at the transport level (including
//!   timeout), any `expect` fails, or - when the request has no `statusCode`
//!   expectation - the status is 400 or above.
//! * A transport error, or a `capture` with `strict: true` that finds nothing,
//!   **aborts** that VU's remaining flow. A failed `expect` does not.
//! * Redirects are not followed and there is no cookie jar yet.

use super::{wait_until, RATE_PER_SCHEDULER};
use crate::cookies::Jar;
use crate::js::JsPool;
use crate::result::EnsureSpec;
use crate::schedule::Schedule;
use crate::timer;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use hyper::{Method as HttpMethod, Request, StatusCode, Uri};
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::TokioExecutor;
use regex::Regex;
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use stressr_script::jsonpath::value_to_string;
use stressr_script::{
    Body, CaptureSource, Expectation, FormPart, JsonPath, Method, Payload, PayloadOrder, Rng, Script, Step, Template,
};
use tokio::sync::Semaphore;
use tokio::time::Instant;

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("{0}")]
    Compile(String),
    #[error("payload: {0}")]
    Payload(String),
    #[error("{0}")]
    Start(String),
}

/// A once-a-second snapshot of a running scenario, for live display.
#[derive(Debug, Clone)]
pub struct Progress {
    pub elapsed: Duration,
    /// Planned length of the schedule (excludes any `--start-at` wait).
    pub planned: Duration,
    pub arrivals_started: u64,
    pub arrivals_planned: u64,
    /// Requests completed so far (including failed ones).
    pub requests: u64,
    pub failed: u64,
    /// Requests completed per second over the last interval.
    pub rps: f64,
    /// Approximate corrected p99 over the last interval (bucketed, within about 12%).
    pub p99_ms: Option<f64>,
    pub in_flight: usize,
}

pub type ProgressFn = Arc<dyn Fn(&Progress) + Send + Sync>;

pub struct ScriptOptions {
    /// Maximum concurrent in-flight requests (per agent when sharded).
    pub max_in_flight: usize,
    /// Seed for scenario choice, variable choice and `$random*` helpers.
    pub seed: u64,
    /// Directory that relative payload paths are resolved against.
    pub base_dir: PathBuf,
    /// Replaces `config.target` when set.
    pub target: Option<String>,
    /// Run only every Nth arrival (this agent's slice). Together, all shards run
    /// exactly the arrivals of an unsharded run, on the same timeline.
    pub shard: Option<ShardInfo>,
    /// Wall-clock time to begin at, so several agents start together. Needs
    /// reasonably synchronised clocks (NTP).
    pub start_at: Option<SystemTime>,
    /// Called about once a second while the run is in progress.
    pub progress: Option<ProgressFn>,
    /// Set this to `true` to stop the run early: no new users start, running users stop at
    /// their next step, and the result so far is returned with `stopped_early` set.
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for ScriptOptions {
    fn default() -> Self {
        Self {
            max_in_flight: 1024,
            seed: 1,
            base_dir: PathBuf::from("."),
            target: None,
            shard: None,
            start_at: None,
            progress: None,
            cancel: None,
        }
    }
}

pub use crate::result::{EnsureCheck, RunResult, ScriptReport, ShardInfo};

// ---------------------------------------------------------------------------
// Compiled script
// ---------------------------------------------------------------------------

enum JsonTpl {
    Lit(Json),
    Str(Template),
    Arr(Vec<JsonTpl>),
    Obj(Vec<(String, JsonTpl)>),
}

impl JsonTpl {
    fn compile(v: &Json) -> Result<JsonTpl, RunError> {
        Ok(match v {
            Json::String(s) => JsonTpl::Str(Template::parse(s).map_err(RunError::Compile)?),
            Json::Array(a) => JsonTpl::Arr(a.iter().map(JsonTpl::compile).collect::<Result<_, _>>()?),
            Json::Object(o) => JsonTpl::Obj(
                o.iter().map(|(k, v)| Ok((k.clone(), JsonTpl::compile(v)?))).collect::<Result<_, RunError>>()?,
            ),
            other => JsonTpl::Lit(other.clone()),
        })
    }

    fn render(&self, vars: &HashMap<String, String>, rng: &mut Rng, missing: &mut u32) -> Json {
        match self {
            JsonTpl::Lit(v) => v.clone(),
            JsonTpl::Str(t) => Json::String(t.render(vars, rng, missing)),
            JsonTpl::Arr(a) => Json::Array(a.iter().map(|x| x.render(vars, rng, missing)).collect()),
            JsonTpl::Obj(o) => Json::Object(o.iter().map(|(k, v)| (k.clone(), v.render(vars, rng, missing))).collect()),
        }
    }
}

enum CBody {
    None,
    Json(JsonTpl),
    Text(Template),
    Form(Vec<(String, Template)>),
    Multipart(Vec<(String, CPart)>),
}

enum CPart {
    Text(Template),
    /// Path template, resolved against the script's folder.
    File(Template),
}

enum CCapSrc {
    Json(JsonPath),
    Header(HeaderName),
    Regex(Regex, usize),
}

struct CCap {
    name: String,
    strict: bool,
    src: CCapSrc,
}

enum CExp {
    Status(Vec<u16>),
    ContentType(String),
    HasProperty(Vec<String>),
    Equals(Template, Template),
    /// Pattern, plus the compiled regex when the pattern has no `{{ }}` in it.
    Matches(Template, Option<Regex>),
}

struct CReq {
    method: hyper::Method,
    label: String,
    url: Template,
    headers: Vec<(HeaderName, Template)>,
    has_content_type: bool,
    query: Vec<(String, Template)>,
    body: CBody,
    captures: Vec<CCap>,
    expects: Vec<CExp>,
    has_status_expect: bool,
    follow_redirect: bool,
    cookies: Vec<(String, Template)>,
    before: Vec<String>,
    after: Vec<String>,
}

enum CStep {
    Call(String),
    Req(Box<CReq>),
    Think(Duration),
    Log(Template),
    Loop(u32, Vec<CStep>),
}

struct CScenario {
    steps: Vec<CStep>,
    setup: Vec<String>,
    teardown: Vec<String>,
}

struct PayloadData {
    fields: Vec<String>,
    rows: Vec<Vec<String>>,
    sequence: bool,
}

struct Compiled {
    target: String,
    timeout: Duration,
    max_redirects: u32,
    cookies: bool,
    base_dir: PathBuf,
    scenarios: Vec<CScenario>,
    /// Cumulative weights, parallel to `scenarios`.
    cumulative: Vec<u64>,
    variables: Vec<(String, Vec<String>)>,
    payload: Option<PayloadData>,
}

fn compile(script: &Script, opts: &ScriptOptions) -> Result<Compiled, RunError> {
    let target = opts.target.clone().unwrap_or_else(|| script.config.target.clone());
    let target = target.trim_end_matches('/').to_string();
    if !(target.starts_with("http://") || target.starts_with("https://")) {
        return Err(RunError::Compile(format!("target `{target}` must start with http:// or https://")));
    }

    let mut defaults: BTreeMap<String, String> = BTreeMap::new();
    defaults.insert("user-agent".into(), concat!("stressr/", env!("CARGO_PKG_VERSION")).into());
    for (k, v) in &script.config.default_headers {
        defaults.insert(k.to_ascii_lowercase(), v.clone());
    }

    let mut scenarios = Vec::new();
    let mut cumulative = Vec::new();
    let mut total = 0u64;
    for s in &script.scenarios {
        total += u64::from(s.weight);
        cumulative.push(total);
        scenarios.push(CScenario {
            steps: compile_steps(&s.flow, &defaults, &script.config.http)?,
            setup: s.setup.clone(),
            teardown: s.teardown.clone(),
        });
    }

    let payload = match &script.config.payload {
        Some(p) => Some(load_payload(&opts.base_dir, p)?),
        None => None,
    };

    Ok(Compiled {
        target,
        timeout: script.config.timeout.unwrap_or(Duration::from_secs(30)),
        max_redirects: script.config.http.max_redirects,
        cookies: script.config.http.cookies,
        base_dir: opts.base_dir.clone(),
        scenarios,
        cumulative,
        variables: script.config.variables.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        payload,
    })
}

fn compile_steps(
    steps: &[Step],
    defaults: &BTreeMap<String, String>,
    http: &stressr_script::HttpOptions,
) -> Result<Vec<CStep>, RunError> {
    steps
        .iter()
        .map(|s| {
            Ok(match s {
                Step::Think(d) => CStep::Think(*d),
                Step::Log(m) => CStep::Log(tpl(m)?),
                Step::Call(n) => CStep::Call(n.clone()),
                Step::Loop { count, steps } => CStep::Loop(*count, compile_steps(steps, defaults, http)?),
                Step::Request(r) => CStep::Req(Box::new(compile_request(r, defaults, http)?)),
            })
        })
        .collect()
}

fn tpl(s: &str) -> Result<Template, RunError> {
    Template::parse(s).map_err(RunError::Compile)
}

fn compile_request(
    r: &stressr_script::Request,
    defaults: &BTreeMap<String, String>,
    http: &stressr_script::HttpOptions,
) -> Result<CReq, RunError> {
    let method = match r.method {
        Method::Get => hyper::Method::GET,
        Method::Post => hyper::Method::POST,
        Method::Put => hyper::Method::PUT,
        Method::Patch => hyper::Method::PATCH,
        Method::Delete => hyper::Method::DELETE,
        Method::Head => hyper::Method::HEAD,
    };
    let label = r.name.clone().unwrap_or_else(|| format!("{} {}", method, r.url));

    let mut merged = defaults.clone();
    for (k, v) in &r.headers {
        merged.insert(k.to_ascii_lowercase(), v.clone());
    }
    let has_content_type = merged.contains_key("content-type");
    let mut headers = Vec::new();
    for (k, v) in &merged {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|_| RunError::Compile(format!("invalid header name `{k}` in `{label}`")))?;
        headers.push((name, tpl(v)?));
    }

    let body = match &r.body {
        Body::None => CBody::None,
        Body::Json(j) => CBody::Json(JsonTpl::compile(j)?),
        Body::Text(t) => CBody::Text(tpl(t)?),
        Body::Form(f) => CBody::Form(f.iter().map(|(k, v)| Ok((k.clone(), tpl(v)?))).collect::<Result<_, RunError>>()?),
        Body::Multipart(f) => CBody::Multipart(
            f.iter()
                .map(|(k, v)| {
                    Ok((
                        k.clone(),
                        match v {
                            FormPart::Text(t) => CPart::Text(tpl(t)?),
                            FormPart::File(p) => CPart::File(tpl(p)?),
                        },
                    ))
                })
                .collect::<Result<_, RunError>>()?,
        ),
    };

    let query = r.query.iter().map(|(k, v)| Ok((k.clone(), tpl(v)?))).collect::<Result<_, RunError>>()?;

    let mut captures = Vec::new();
    for c in &r.capture {
        let src = match &c.from {
            CaptureSource::Json(p) => CCapSrc::Json(JsonPath::parse(p).map_err(RunError::Compile)?),
            CaptureSource::Header(h) => CCapSrc::Header(
                HeaderName::from_bytes(h.as_bytes())
                    .map_err(|_| RunError::Compile(format!("invalid header name `{h}` in capture")))?,
            ),
            CaptureSource::Regex { pattern, group } => CCapSrc::Regex(
                Regex::new(pattern).map_err(|e| RunError::Compile(format!("invalid regex `{pattern}`: {e}")))?,
                *group,
            ),
        };
        captures.push(CCap { name: c.name.clone(), strict: c.strict, src });
    }

    let mut expects = Vec::new();
    let mut has_status_expect = false;
    for e in &r.expect {
        expects.push(match e {
            Expectation::StatusCode(c) => {
                has_status_expect = true;
                CExp::Status(c.clone())
            }
            Expectation::ContentType(t) => CExp::ContentType(t.to_ascii_lowercase()),
            Expectation::HasProperty(p) => CExp::HasProperty(p.split('.').map(str::to_string).collect()),
            Expectation::Equals(a, b) => CExp::Equals(tpl(a)?, tpl(b)?),
            Expectation::MatchesRegexp(p) => {
                let fixed = if p.contains("{{") {
                    None
                } else {
                    Some(Regex::new(p).map_err(|e| RunError::Compile(format!("invalid regex `{p}`: {e}")))?)
                };
                CExp::Matches(tpl(p)?, fixed)
            }
        });
    }

    Ok(CReq {
        method,
        label,
        url: tpl(&r.url)?,
        headers,
        has_content_type,
        query,
        body,
        captures,
        expects,
        has_status_expect,
        follow_redirect: r.follow_redirect.unwrap_or(http.follow_redirects),
        cookies: r.cookie.iter().map(|(k, v)| Ok((k.clone(), tpl(v)?))).collect::<Result<_, RunError>>()?,
        before: r.before.clone(),
        after: r.after.clone(),
    })
}

// ---------------------------------------------------------------------------
// Payload (CSV)
// ---------------------------------------------------------------------------

fn load_payload(base: &Path, p: &Payload) -> Result<PayloadData, RunError> {
    let path = if Path::new(&p.path).is_absolute() { PathBuf::from(&p.path) } else { base.join(&p.path) };
    let text = std::fs::read_to_string(&path)
        .map_err(|e| RunError::Payload(format!("cannot read {}: {e}", path.display())))?;
    let mut rows = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() || (i == 0 && p.skip_header) {
            continue;
        }
        let cols = parse_csv_line(line);
        if cols.len() < p.fields.len() {
            return Err(RunError::Payload(format!(
                "{} line {}: expected at least {} columns, found {}",
                path.display(),
                i + 1,
                p.fields.len(),
                cols.len()
            )));
        }
        rows.push(cols);
    }
    if rows.is_empty() {
        return Err(RunError::Payload(format!("{} has no data rows", path.display())));
    }
    Ok(PayloadData { fields: p.fields.clone(), rows, sequence: p.order == PayloadOrder::Sequence })
}

/// Minimal CSV: commas, optional double quotes with `""` escapes. Quoted
/// fields cannot span lines.
fn parse_csv_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, in_q) {
            ('"', true) if chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            ('"', _) => in_q = !in_q,
            (',', false) => out.push(std::mem::take(&mut cur)),
            (c, _) => cur.push(c),
        }
    }
    out.push(cur);
    out
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

type HttpsClient = Client<hyper_rustls::HttpsConnector<HttpConnector>, Full<Bytes>>;

type Stats = RunResult;

/// Lock-free counters for the live view. Latencies go into 256 log-scale buckets
/// (4 per power of two), which is plenty for a progress line and costs one atomic add.
struct Live {
    arrivals: AtomicU64,
    requests: AtomicU64,
    failed: AtomicU64,
    buckets: Vec<AtomicU64>,
}

impl Live {
    fn new() -> Live {
        Live {
            arrivals: AtomicU64::new(0),
            requests: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            buckets: (0..256).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    fn record(&self, corrected: Duration, failed: bool) {
        self.requests.fetch_add(1, Ordering::Relaxed);
        if failed {
            self.failed.fetch_add(1, Ordering::Relaxed);
        }
        let us = (corrected.as_micros() as u64).max(1);
        self.buckets[bucket_of(us)].fetch_add(1, Ordering::Relaxed);
    }
}

fn bucket_of(us: u64) -> usize {
    let log = 63 - us.leading_zeros() as usize;
    // The two bits after the leading one; shifting left first keeps this right for log < 2.
    let sub = ((((us as u128) << 2) >> log) & 3) as usize;
    (log * 4 + sub).min(255)
}

/// Upper edge of a bucket, in microseconds.
fn bucket_upper_us(i: usize) -> f64 {
    let (log, sub) = (i / 4, i % 4);
    (5 + sub) as f64 * 2f64.powi(log as i32 - 2)
}

struct Shared {
    cancel: Arc<AtomicBool>,
    live: Live,
    c: Compiled,
    client: HttpsClient,
    permits: Semaphore,
    /// JavaScript hooks, when the script has any.
    hooks: Option<JsPool>,
    /// Hook error messages already printed, so a failing hook does not flood stderr.
    hook_messages: Mutex<std::collections::HashSet<String>>,
    /// Uploaded files, read once and shared by every virtual user.
    files: Mutex<HashMap<PathBuf, Bytes>>,
    shards: Vec<Mutex<Stats>>,
    seed: u64,
}

struct VuState {
    vars: HashMap<String, String>,
    rng: Rng,
    /// When the next request was supposed to start.
    ready: Instant,
    shard: usize,
    jar: Jar,
}

/// Waits until `deadline`, or returns false as soon as `cancel` is set.
async fn wait_cancellable(deadline: Instant, cancel: &AtomicBool) -> bool {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let now = Instant::now();
        if deadline <= now + Duration::from_millis(50) {
            wait_until(deadline).await;
            return !cancel.load(Ordering::Relaxed);
        }
        tokio::time::sleep((deadline - now).min(Duration::from_millis(100))).await;
    }
}

/// Loads the hooks file and checks that every function the scenarios use is exported.
fn start_hooks(script: &Script, base_dir: &Path, file: &str) -> Result<JsPool, RunError> {
    let path = base_dir.join(file);
    let source = std::fs::read_to_string(&path)
        .map_err(|e| RunError::Compile(format!("cannot read hooks file {}: {e}", path.display())))?;
    let needed: Vec<String> = script.hook_names().into_iter().collect();
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4);
    JsPool::start(&source, file, &needed, threads).map_err(RunError::Compile)
}

/// Checks a script's hooks without running it: the file loads and exports every function used.
pub fn check_hooks(script: &Script, base_dir: &Path) -> Result<(), RunError> {
    match &script.config.hooks {
        Some(file) => start_hooks(script, base_dir, file).map(drop),
        None => Ok(()),
    }
}

/// Runs the script and evaluates its `ensure` checks.
pub async fn run_script(script: &Script, opts: ScriptOptions) -> Result<ScriptReport, RunError> {
    Ok(run_script_result(script, opts).await?.report())
}

/// Runs the script and returns the raw, mergeable result (what an agent writes to disk).
pub async fn run_script_result(script: &Script, opts: ScriptOptions) -> Result<RunResult, RunError> {
    let _timer = timer::HighResTimer::acquire();

    let (shard_index0, shard_count) = match opts.shard {
        None => (0u64, 1u64),
        Some(s) if s.count >= 1 && (1..=s.count).contains(&s.index) => (u64::from(s.index) - 1, u64::from(s.count)),
        Some(s) => {
            return Err(RunError::Start(format!("invalid shard {}/{}: index must be 1..=count", s.index, s.count)))
        }
    };

    // Work out the start time first, so a bad --start-at fails before any work is done.
    let start_delay = match opts.start_at {
        None => Duration::ZERO,
        Some(t) => match t.duration_since(SystemTime::now()) {
            Ok(d) => d,
            Err(e) if e.duration() <= Duration::from_secs(5) => Duration::ZERO,
            Err(e) => {
                return Err(RunError::Start(format!("start time is {:.0}s in the past", e.duration().as_secs_f64())))
            }
        },
    };

    let compiled = compile(script, &opts)?;

    let mut http = HttpConnector::new();
    http.enforce_http(false);
    http.set_nodelay(true);
    let builder = hyper_rustls::HttpsConnectorBuilder::new().with_webpki_roots().https_or_http().enable_http1();
    // Offering h2 in ALPN lets a server pick HTTP/2; cleartext http:// stays on HTTP/1.1.
    let https = if script.config.http.http2 {
        builder.enable_http2().wrap_connector(http)
    } else {
        builder.wrap_connector(http)
    };
    let client: HttpsClient =
        Client::builder(TokioExecutor::new()).pool_max_idle_per_host(opts.max_in_flight).build(https);

    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    let stat_shards = workers.max(2) * 2;
    let hooks = match &script.config.hooks {
        Some(file) => Some(start_hooks(script, &opts.base_dir, file)?),
        None => None,
    };

    let shared = Arc::new(Shared {
        cancel: opts.cancel.clone().unwrap_or_default(),
        c: compiled,
        client,
        permits: Semaphore::new(opts.max_in_flight),
        files: Mutex::default(),
        hooks,
        hook_messages: Mutex::default(),
        shards: (0..stat_shards).map(|_| Mutex::new(Stats::default())).collect(),
        seed: opts.seed,
        live: Live::new(),
    });

    let schedule = Arc::new(Schedule::new(&script.config.phases));
    // This agent runs global arrivals n = shard_index0, shard_index0 + shard_count, ...
    let global_total = schedule.total();
    let local_total = if global_total > shard_index0 { (global_total - shard_index0).div_ceil(shard_count) } else { 0 };
    let local_peak = schedule.peak_rate() / shard_count as f64;
    let schedulers = ((local_peak / RATE_PER_SCHEDULER).ceil() as usize).clamp(1, workers.max(1));
    let pending = Arc::new(AtomicU64::new(0));
    let start_unix_ms = SystemTime::now()
        .checked_add(start_delay)
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    let start = Instant::now() + start_delay;

    let ticker = opts.progress.clone().map(|cb| {
        let sh = shared.clone();
        let planned = script.total_duration();
        let max_in_flight = opts.max_in_flight;
        tokio::spawn(async move {
            let period = Duration::from_secs(1);
            let mut iv = tokio::time::interval_at(start + period, period);
            let mut prev_buckets = vec![0u64; 256];
            let (mut prev_requests, mut last) = (0u64, start);
            loop {
                iv.tick().await;
                let now = Instant::now();
                let requests = sh.live.requests.load(Ordering::Relaxed);
                let cur: Vec<u64> = sh.live.buckets.iter().map(|b| b.load(Ordering::Relaxed)).collect();
                let window: u64 = cur.iter().zip(&prev_buckets).map(|(c, p)| c - p).sum();
                let p99_ms = (window > 0).then(|| {
                    let target = (window as f64 * 0.99).ceil() as u64;
                    let mut acc = 0u64;
                    let mut idx = 255;
                    for (i, (c, p)) in cur.iter().zip(&prev_buckets).enumerate() {
                        acc += c - p;
                        if acc >= target {
                            idx = i;
                            break;
                        }
                    }
                    bucket_upper_us(idx) / 1000.0
                });
                let secs = now.saturating_duration_since(last).as_secs_f64().max(1e-3);
                cb(&Progress {
                    elapsed: now.saturating_duration_since(start),
                    planned,
                    arrivals_started: sh.live.arrivals.load(Ordering::Relaxed),
                    arrivals_planned: local_total,
                    requests,
                    failed: sh.live.failed.load(Ordering::Relaxed),
                    rps: (requests - prev_requests) as f64 / secs,
                    p99_ms,
                    in_flight: max_in_flight.saturating_sub(sh.permits.available_permits()),
                });
                prev_buckets = cur;
                prev_requests = requests;
                last = now;
            }
        })
    });

    let mut handles = Vec::new();
    for j in 0..schedulers {
        let (sh, sched, pending) = (shared.clone(), schedule.clone(), pending.clone());
        handles.push(tokio::spawn(async move {
            let mut m = j as u64; // index within this agent's slice
            while m < local_total {
                let n = shard_index0 + m * shard_count; // global arrival index
                let intended = start + sched.time_of(n);
                if !wait_cancellable(intended, &sh.cancel).await {
                    break;
                }
                pending.fetch_add(1, Ordering::Relaxed);
                let (sh, pending) = (sh.clone(), pending.clone());
                tokio::spawn(async move {
                    run_vu(&sh, n, intended).await;
                    pending.fetch_sub(1, Ordering::Release);
                });
                m += schedulers as u64;
            }
        }));
    }
    for h in handles {
        let _ = h.await;
    }
    while pending.load(Ordering::Acquire) > 0 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let wall = Instant::now().saturating_duration_since(start);
    if let Some(t) = ticker {
        t.abort();
    }

    let mut all = Stats::default();
    for s in &shared.shards {
        all.absorb(&s.lock().unwrap());
    }
    all.wall_seconds = wall.as_secs_f64();
    all.planned_arrivals = local_total;
    all.shards = opts.shard.into_iter().collect();
    all.start_unix_ms = start_unix_ms;
    all.ensure = EnsureSpec::from_script(&script.config.ensure);
    all.stopped_early = shared.cancel.load(Ordering::Relaxed);
    Ok(all)
}

async fn run_vu(sh: &Shared, n: u64, intended: Instant) {
    let mut rng = Rng::new(sh.seed ^ n.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let total_weight = *sh.c.cumulative.last().expect("at least one scenario");
    let pick = rng.next_u64() % total_weight;
    let idx = sh.c.cumulative.iter().position(|&c| pick < c).unwrap_or(0);

    let mut vars = HashMap::new();
    for (k, vals) in &sh.c.variables {
        vars.insert(k.clone(), vals[rng.index(vals.len())].clone());
    }
    if let Some(p) = &sh.c.payload {
        // `sequence` follows the global arrival index, so it is the same whether or
        // not the run is sharded.
        let i = if p.sequence { n as usize % p.rows.len() } else { rng.index(p.rows.len()) };
        for (f, v) in p.fields.iter().zip(&p.rows[i]) {
            vars.insert(f.clone(), v.clone());
        }
    }

    let shard = (n as usize) % sh.shards.len();
    sh.live.arrivals.fetch_add(1, Ordering::Relaxed);
    sh.shards[shard].lock().unwrap().vus_started += 1;
    let mut st = VuState { vars, rng, ready: intended, shard, jar: Jar::default() };
    let sc = &sh.c.scenarios[idx];
    let mut ok = run_hook_list(sh, &mut st, &sc.setup).await;
    if ok {
        ok = run_steps(sh, &sc.steps, &mut st).await;
        // teardown runs even when the flow stopped early; its own failure still counts
        ok = run_hook_list(sh, &mut st, &sc.teardown).await && ok;
    }
    let mut g = sh.shards[shard].lock().unwrap();
    if ok {
        g.vus_completed += 1;
    } else if !sh.cancel.load(Ordering::Relaxed) {
        // users cut short by a stop request are neither completed nor aborted
        g.vus_aborted += 1;
    }
}

type BoxFut<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

/// Returns false if the VU should stop.
fn run_steps<'a>(sh: &'a Shared, steps: &'a [CStep], st: &'a mut VuState) -> BoxFut<'a> {
    Box::pin(async move {
        for step in steps {
            if sh.cancel.load(Ordering::Relaxed) {
                return false;
            }
            match step {
                CStep::Think(d) => {
                    if !wait_cancellable(st.ready + *d, &sh.cancel).await {
                        return false;
                    }
                    // Think time is simulated user behaviour, not part of the system under
                    // test: restart the latency clock when it ends, so timer lateness while
                    // waking up is not charged to the next request.
                    st.ready = Instant::now();
                }
                CStep::Call(name) => {
                    if run_hook(sh, st, name, None).await.is_err() {
                        return false;
                    }
                }
                CStep::Log(m) => {
                    let mut missing = 0;
                    eprintln!("{}", m.render(&st.vars, &mut st.rng, &mut missing));
                }
                CStep::Req(r) => {
                    if !do_request(sh, r, st).await {
                        return false;
                    }
                }
                CStep::Loop(count, inner) => {
                    for _ in 0..*count {
                        if !run_steps(sh, inner, st).await {
                            return false;
                        }
                    }
                }
            }
        }
        true
    })
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A request that can be sent again (redirects need the pieces, not a consumed `Request`).
struct Built {
    method: HttpMethod,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
    /// Cookies the script asked to send with this request.
    cookies: Vec<(String, String)>,
}

fn build_request(sh: &Shared, r: &CReq, st: &mut VuState, missing: &mut u32) -> Result<Built, String> {
    let rendered = r.url.render(&st.vars, &mut st.rng, missing);
    let mut url = if rendered.starts_with("http://") || rendered.starts_with("https://") {
        rendered
    } else if rendered.starts_with('/') {
        format!("{}{}", sh.c.target, rendered)
    } else {
        return Err(format!("url `{rendered}` is not absolute and does not start with `/`"));
    };
    for (i, (k, v)) in r.query.iter().enumerate() {
        let sep = if i == 0 && !url.contains('?') { '?' } else { '&' };
        url.push(sep);
        url.push_str(&pct_encode(k));
        url.push('=');
        url.push_str(&pct_encode(&v.render(&st.vars, &mut st.rng, missing)));
    }
    let uri: Uri = url.parse().map_err(|e| format!("invalid url `{url}`: {e}"))?;

    let mut headers = HeaderMap::new();
    for (name, t) in &r.headers {
        let v = t.render(&st.vars, &mut st.rng, missing);
        let hv = HeaderValue::from_str(&v).map_err(|_| format!("invalid value for header `{name}`"))?;
        headers.append(name.clone(), hv);
    }
    let mut cookies = Vec::new();
    for (k, t) in &r.cookies {
        cookies.push((k.clone(), t.render(&st.vars, &mut st.rng, missing)));
    }

    let (body, ctype): (Vec<u8>, Option<std::borrow::Cow<'static, str>>) = match &r.body {
        CBody::None => (Vec::new(), None),
        CBody::Text(t) => (t.render(&st.vars, &mut st.rng, missing).into_bytes(), None),
        CBody::Json(j) => (
            serde_json::to_vec(&j.render(&st.vars, &mut st.rng, missing)).map_err(|e| e.to_string())?,
            Some("application/json".into()),
        ),
        CBody::Form(f) => {
            let parts: Vec<String> = f
                .iter()
                .map(|(k, v)| format!("{}={}", pct_encode(k), pct_encode(&v.render(&st.vars, &mut st.rng, missing))))
                .collect();
            (parts.join("&").into_bytes(), Some("application/x-www-form-urlencoded".into()))
        }
        CBody::Multipart(parts) => {
            let boundary = format!("----stressr{:016x}{:016x}", st.rng.next_u64(), st.rng.next_u64());
            let mut out = Vec::new();
            for (name, part) in parts {
                out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
                let name = quote_header(name);
                match part {
                    CPart::Text(t) => {
                        let v = t.render(&st.vars, &mut st.rng, missing);
                        out.extend_from_slice(
                            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
                        );
                        out.extend_from_slice(v.as_bytes());
                    }
                    CPart::File(p) => {
                        let rendered = p.render(&st.vars, &mut st.rng, missing);
                        let path = sh.c.base_dir.join(&rendered);
                        let data = read_cached(sh, &path)?;
                        let file = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                        out.extend_from_slice(
                            format!(
                                "Content-Disposition: form-data; name=\"{name}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                                quote_header(file),
                                mime_for(&path)
                            )
                            .as_bytes(),
                        );
                        out.extend_from_slice(&data);
                    }
                }
                out.extend_from_slice(b"\r\n");
            }
            out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
            (out, Some(format!("multipart/form-data; boundary={boundary}").into()))
        }
    };
    if let (Some(ct), false) = (ctype, r.has_content_type) {
        headers.insert("content-type", HeaderValue::from_str(&ct).map_err(|e| e.to_string())?);
    }
    Ok(Built { method: r.method.clone(), uri, headers, body: Bytes::from(body), cookies })
}

/// Where a 3xx response sends us next, if it is one we follow.
fn redirect_target(current: &Uri, status: StatusCode, headers: &HeaderMap) -> Option<Result<Uri, String>> {
    if !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let loc = headers.get("location")?.to_str().ok()?;
    let next = url::Url::parse(&current.to_string())
        .and_then(|base| base.join(loc))
        .map_err(|e| format!("bad redirect location `{loc}`: {e}"))
        .and_then(|u| match u.scheme() {
            "http" | "https" => u.as_str().parse::<Uri>().map_err(|e| format!("bad redirect location `{loc}`: {e}")),
            other => Err(format!("redirect to unsupported scheme `{other}`")),
        });
    Some(next)
}

fn same_origin(a: &Uri, b: &Uri) -> bool {
    a.scheme() == b.scheme() && a.authority().map(|x| x.as_str()) == b.authority().map(|x| x.as_str())
}

/// Sends a request, following redirects and keeping cookies, until a final response arrives.
async fn fetch(
    sh: &Shared,
    mut built: Built,
    follow: bool,
    jar: &mut Jar,
) -> Result<(hyper::http::response::Parts, Bytes), String> {
    let mut hops = 0u32;
    let mut script_cookies = std::mem::take(&mut built.cookies);
    loop {
        let host = built.uri.host().unwrap_or_default().to_string();
        let https = built.uri.scheme_str() == Some("https");
        let path = built.uri.path().to_string();
        let now = SystemTime::now();

        let mut cookie_header = String::new();
        if sh.c.cookies {
            for (k, v) in script_cookies.drain(..) {
                jar.set(&k, &v, &host);
            }
            if let Some(h) = jar.header(&host, &path, https, now) {
                cookie_header = h;
            }
        } else {
            let extra: Vec<String> = script_cookies.drain(..).map(|(k, v)| format!("{k}={v}")).collect();
            cookie_header = extra.join("; ");
        }

        let mut req = Request::builder()
            .method(built.method.clone())
            .uri(built.uri.clone())
            .body(Full::new(built.body.clone()))
            .map_err(|e| e.to_string())?;
        *req.headers_mut() = built.headers.clone();
        if !cookie_header.is_empty() {
            let merged = match built.headers.get("cookie").and_then(|v| v.to_str().ok()) {
                Some(own) => format!("{own}; {cookie_header}"),
                None => cookie_header,
            };
            req.headers_mut().insert("cookie", HeaderValue::from_str(&merged).map_err(|e| e.to_string())?);
        }

        let resp = sh.client.request(req).await.map_err(|e| describe(&e))?;
        let (parts, body) = resp.into_parts();
        let bytes = body.collect().await.map_err(|e| describe(&e))?.to_bytes();

        if sh.c.cookies {
            for v in parts.headers.get_all("set-cookie") {
                if let Ok(v) = v.to_str() {
                    jar.store(v, &host, &path, SystemTime::now());
                }
            }
        }

        if !follow {
            return Ok((parts, bytes));
        }
        let Some(next) = redirect_target(&built.uri, parts.status, &parts.headers) else { return Ok((parts, bytes)) };
        let next = next?;
        hops += 1;
        if hops > sh.c.max_redirects {
            return Err(format!("stopped after {} redirects", sh.c.max_redirects));
        }
        if !same_origin(&built.uri, &next) {
            built.headers.remove("authorization");
            built.headers.remove("cookie");
        }
        // Browsers turn POST into GET on 301/302 and always on 303; 307/308 replay the request as it was.
        let status = parts.status.as_u16();
        let to_get = status == 303 && built.method != HttpMethod::HEAD
            || matches!(status, 301 | 302) && built.method == HttpMethod::POST;
        if to_get {
            built.method = HttpMethod::GET;
            built.body = Bytes::new();
            built.headers.remove("content-type");
            built.headers.remove("content-length");
        }
        built.uri = next;
    }
}

/// Escapes a value for use inside a quoted `Content-Disposition` parameter.
fn quote_header(s: &str) -> String {
    s.replace('"', "%22").replace(['\r', '\n'], "")
}

fn mime_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("txt") => "text/plain",
        Some("csv") => "text/csv",
        Some("html" | "htm") => "text/html",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

/// Reads an upload once; later requests share the bytes.
fn read_cached(sh: &Shared, path: &Path) -> Result<Bytes, String> {
    if let Some(b) = sh.files.lock().unwrap().get(path) {
        return Ok(b.clone());
    }
    let data = Bytes::from(std::fs::read(path).map_err(|e| format!("cannot read upload {}: {e}", path.display()))?);
    sh.files.lock().unwrap().insert(path.to_path_buf(), data.clone());
    Ok(data)
}

fn json_at<'a>(root: &'a Json, path: &[String]) -> Option<&'a Json> {
    let mut cur = root;
    for p in path {
        cur = match cur {
            Json::Object(m) => m.get(p)?,
            Json::Array(a) => a.get(p.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

async fn do_request(sh: &Shared, r: &CReq, st: &mut VuState) -> bool {
    let mut missing = 0u32;
    let mut req = match build_request(sh, r, st, &mut missing) {
        Ok(req) => req,
        Err(_) => {
            // Could not even build the request: count it as a failed, aborted request.
            note_cause(sh, st, "request could not be built");
            let corrected = Instant::now().saturating_duration_since(st.ready);
            record_error(sh, st, r, corrected, missing);
            return false;
        }
    };
    let mut hook_failures = 0u64;
    for name in &r.before {
        let sent_view = request_to_json(&req);
        let applied = match run_hook(sh, st, name, Some(&sent_view)).await {
            Ok(h) => {
                hook_failures += h.failures;
                match &h.arg {
                    Some(j) => apply_request_json(sh, &mut req, j),
                    None => Ok(()),
                }
            }
            Err(()) => Err(String::new()),
        };
        if let Err(e) = applied {
            if !e.is_empty() {
                note_hook_message(sh, &format!("hook `{name}` left an invalid request: {e}"));
                sh.shards[st.shard].lock().unwrap().hook_errors += 1;
            }
            let corrected = Instant::now().saturating_duration_since(st.ready);
            record_error(sh, st, r, corrected, missing);
            return false;
        }
    }

    let permit = sh.permits.acquire().await.expect("semaphore open");
    let sent = Instant::now();
    let outcome = tokio::time::timeout(sh.c.timeout, fetch(sh, req, r.follow_redirect, &mut st.jar)).await;
    let done = Instant::now();
    drop(permit);

    let corrected = done.saturating_duration_since(st.ready);
    let service = done.saturating_duration_since(sent);
    st.ready = done;

    let (parts, bytes) = match outcome {
        Ok(Ok(x)) => x,
        Ok(Err(e)) => {
            note_cause(sh, st, &classify(&e));
            record_error(sh, st, r, corrected, missing);
            return false;
        }
        Err(_) => {
            note_cause(sh, st, &format!("timed out after {}s", sh.c.timeout.as_secs()));
            record_error(sh, st, r, corrected, missing);
            return false;
        }
    };
    let status = parts.status.as_u16();

    // Parse the body as JSON at most once, and only if something needs it.
    let mut json: Option<Option<Json>> = None;
    let mut body_json =
        |bytes: &Bytes| -> Option<Json> { json.get_or_insert_with(|| serde_json::from_slice(bytes).ok()).clone() };

    let mut expect_failures = 0u64;
    for e in &r.expects {
        let ok = match e {
            CExp::Status(codes) => codes.contains(&status),
            CExp::ContentType(want) => parts
                .headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.to_ascii_lowercase().contains(want.as_str())),
            CExp::HasProperty(path) => body_json(&bytes).is_some_and(|j| json_at(&j, path).is_some()),
            CExp::Matches(pattern, fixed) => {
                let text = String::from_utf8_lossy(&bytes);
                match fixed {
                    Some(re) => re.is_match(&text),
                    // A filled-in pattern that is not a valid regex simply fails.
                    None => Regex::new(&pattern.render(&st.vars, &mut st.rng, &mut missing))
                        .is_ok_and(|re| re.is_match(&text)),
                }
            }
            CExp::Equals(a, b) => {
                let a = a.render(&st.vars, &mut st.rng, &mut missing);
                let b = b.render(&st.vars, &mut st.rng, &mut missing);
                a == b
            }
        };
        if !ok {
            expect_failures += 1;
        }
    }

    let mut capture_failures = 0u64;
    let mut abort = false;
    for c in &r.captures {
        let value = match &c.src {
            CCapSrc::Json(path) => body_json(&bytes).and_then(|j| path.eval(&j).map(value_to_string)),
            CCapSrc::Header(h) => parts.headers.get(h).and_then(|v| v.to_str().ok()).map(str::to_string),
            CCapSrc::Regex(re, group) => std::str::from_utf8(&bytes)
                .ok()
                .and_then(|t| re.captures(t))
                .and_then(|caps| caps.get(*group))
                .map(|m| m.as_str().to_string()),
        };
        match value {
            Some(v) => {
                st.vars.insert(c.name.clone(), v);
            }
            None => {
                if c.strict {
                    capture_failures += 1;
                    abort = true;
                }
            }
        }
    }

    expect_failures += hook_failures;
    if !r.after.is_empty() {
        let res = serde_json::json!({
            "status": status,
            "headers": headers_to_json(&parts.headers),
            "body": String::from_utf8_lossy(&bytes),
        });
        for name in &r.after {
            match run_hook(sh, st, name, Some(&res)).await {
                Ok(h) => expect_failures += h.failures,
                Err(()) => {
                    abort = true;
                    expect_failures += 1;
                    break;
                }
            }
        }
    }

    let failed = expect_failures > 0 || capture_failures > 0 || (!r.has_status_expect && status >= 400);

    sh.live.record(corrected, failed);
    let mut g = sh.shards[st.shard].lock().unwrap();
    g.overall.record_response(status, corrected, service);
    g.by_label.entry(r.label.clone()).or_default().record_response(status, corrected, service);
    g.expect_failures += expect_failures;
    g.capture_failures += capture_failures;
    g.missing_vars += u64::from(missing);
    if failed {
        g.failed += 1;
    }
    !abort
}

/// What a hook call did, once applied to the virtual user.
struct HookRun {
    arg: Option<Json>,
    /// `ctx.fail(...)` calls.
    failures: u64,
}

/// Calls hook `name`, applies its variable changes to the user and records its counters.
/// `Err` means the hook threw, never finished or timed out; it has been counted and reported.
async fn run_hook(sh: &Shared, st: &mut VuState, name: &str, arg: Option<&Json>) -> Result<HookRun, ()> {
    let pool = sh.hooks.as_ref().expect("hooks are loaded when a script uses them");
    match pool.call(name, arg, &st.vars).await {
        Ok(o) => {
            st.vars = o.vars;
            for m in &o.failures {
                note_hook_message(sh, &format!("hook `{name}` reported a failure: {m}"));
            }
            if !o.counts.is_empty() {
                let mut g = sh.shards[st.shard].lock().unwrap();
                for (k, v) in o.counts {
                    *g.counters.entry(k).or_default() += v;
                }
            }
            Ok(HookRun { arg: o.arg, failures: o.failures.len() as u64 })
        }
        Err(e) => {
            note_hook_message(sh, &format!("hook error: {e}"));
            sh.shards[st.shard].lock().unwrap().hook_errors += 1;
            Err(())
        }
    }
}

/// Prints a hook message to stderr the first time it is seen (up to 20 distinct ones).
fn note_hook_message(sh: &Shared, msg: &str) {
    let mut seen = sh.hook_messages.lock().unwrap();
    if seen.len() < 20 && seen.insert(msg.to_string()) {
        eprintln!("{msg}");
    }
}

/// Runs a list of hooks in order. False means one failed and the user should stop.
async fn run_hook_list(sh: &Shared, st: &mut VuState, names: &[String]) -> bool {
    for n in names {
        if run_hook(sh, st, n, None).await.is_err() {
            return false;
        }
    }
    true
}

fn headers_to_json(h: &HeaderMap) -> Json {
    let mut m = serde_json::Map::new();
    for (k, v) in h {
        let v = String::from_utf8_lossy(v.as_bytes()).into_owned();
        match m.get_mut(k.as_str()) {
            Some(Json::String(old)) => {
                old.push_str(", ");
                old.push_str(&v);
            }
            _ => {
                m.insert(k.as_str().to_string(), Json::String(v));
            }
        }
    }
    Json::Object(m)
}

/// The request as a hook sees it: `{ method, url, headers, body }`.
fn request_to_json(b: &Built) -> Json {
    serde_json::json!({
        "method": b.method.as_str(),
        "url": b.uri.to_string(),
        "headers": headers_to_json(&b.headers),
        "body": std::str::from_utf8(&b.body).map_or(Json::Null, |s| Json::String(s.to_string())),
    })
}

/// Applies what a `before` hook left in the request object.
fn apply_request_json(sh: &Shared, b: &mut Built, j: &Json) -> Result<(), String> {
    if let Some(m) = j.get("method").and_then(Json::as_str) {
        b.method =
            HttpMethod::from_bytes(m.to_ascii_uppercase().as_bytes()).map_err(|_| format!("bad method `{m}`"))?;
    }
    if let Some(u) = j.get("url").and_then(Json::as_str) {
        let full = if u.starts_with('/') { format!("{}{}", sh.c.target, u) } else { u.to_string() };
        let uri: Uri = full.parse().map_err(|e| format!("bad url `{u}`: {e}"))?;
        if !matches!(uri.scheme_str(), Some("http" | "https")) {
            return Err(format!("url `{u}` must be absolute (http:// or https://) or start with `/`"));
        }
        b.uri = uri;
    }
    if let Some(h) = j.get("headers").and_then(Json::as_object) {
        let mut map = HeaderMap::new();
        for (k, v) in h {
            let name = HeaderName::from_bytes(k.as_bytes()).map_err(|_| format!("bad header name `{k}`"))?;
            let values: Vec<String> = match v {
                Json::Null => continue,
                Json::Array(a) => a.iter().filter_map(header_text).collect(),
                other => header_text(other).into_iter().collect(),
            };
            for t in values {
                map.append(name.clone(), HeaderValue::from_str(&t).map_err(|_| format!("bad value for header `{k}`"))?);
            }
        }
        b.headers = map;
    }
    match j.get("body") {
        Some(Json::String(s)) => {
            if b.body.as_ref() != s.as_bytes() {
                b.body = Bytes::from(s.clone());
            }
        }
        Some(Json::Null) | None => {}
        Some(_) => return Err("`body` must be a string (use JSON.stringify for objects)".into()),
    }
    Ok(())
}

fn header_text(v: &Json) -> Option<String> {
    match v {
        Json::String(s) => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        Json::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Joins an error with everything beneath it ("client error (Connect): tcp connect error: ...").
fn describe(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        out.push_str(": ");
        out.push_str(&c.to_string());
        cur = c.source();
    }
    out
}

/// Maps a transport error message to a short, stable cause for the report.
fn classify(msg: &str) -> String {
    let m = msg.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| m.contains(w));
    if has(&["refused", "10061"]) {
        "connection refused".into()
    } else if has(&["dns error", "failed to lookup", "no such host", "name or service", "11001", "nodename"]) {
        "DNS lookup failed".into()
    } else if has(&["timed out", "10060", "timeout"]) {
        "connection timed out".into()
    } else if has(&["certificate", "invalid peer", "tls", "handshake"]) {
        "TLS or certificate error".into()
    } else if has(&["reset", "forcibly closed", "10054", "broken pipe", "closed before"]) {
        "connection reset by the server".into()
    } else if has(&["redirect"]) {
        "too many redirects".into()
    } else {
        let short: String = msg.chars().take(80).collect();
        format!("other: {short}")
    }
}

fn note_cause(sh: &Shared, st: &VuState, cause: &str) {
    let mut g = sh.shards[st.shard].lock().unwrap();
    if g.error_causes.len() < 20 || g.error_causes.contains_key(cause) {
        *g.error_causes.entry(cause.to_string()).or_default() += 1;
    }
}

fn record_error(sh: &Shared, st: &VuState, r: &CReq, corrected: Duration, missing: u32) {
    sh.live.record(corrected, true);
    let mut g = sh.shards[st.shard].lock().unwrap();
    g.overall.record_error(corrected);
    g.by_label.entry(r.label.clone()).or_default().record_error(corrected);
    g.failed += 1;
    g.missing_vars += u64::from(missing);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_errors_get_a_readable_cause() {
        let c = |m: &str| classify(m);
        assert_eq!(c("client error (Connect): tcp connect error: No connection could be made because the target machine actively refused it. (os error 10061)"), "connection refused");
        assert_eq!(c("client error (Connect): dns error: failed to lookup address information"), "DNS lookup failed");
        assert_eq!(c("tcp connect error: A connection attempt failed ... (os error 10060)"), "connection timed out");
        assert_eq!(c("invalid peer certificate: UnknownIssuer"), "TLS or certificate error");
        assert_eq!(c("connection closed before message completed"), "connection reset by the server");
        assert!(c("something odd").starts_with("other: something odd"));
    }

    #[test]
    fn csv_lines() {
        assert_eq!(parse_csv_line("a,b,c"), vec!["a", "b", "c"]);
        assert_eq!(parse_csv_line("\"a,b\",c"), vec!["a,b", "c"]);
        assert_eq!(parse_csv_line("\"say \"\"hi\"\"\",x"), vec!["say \"hi\"", "x"]);
        assert_eq!(parse_csv_line("a,,c"), vec!["a", "", "c"]);
    }

    #[test]
    fn latency_buckets_are_ordered_and_tight() {
        // monotonic, and the bucket's upper edge is within ~25% above the value
        let mut prev = 0;
        for us in [1u64, 2, 3, 7, 100, 999, 1_000, 12_345, 1_000_000, 59_000_000] {
            let b = bucket_of(us);
            assert!(b >= prev, "{us}");
            prev = b;
            let upper = bucket_upper_us(b);
            assert!(upper >= us as f64 && upper <= us as f64 * 1.25 + 1.0, "{us} -> {upper}");
        }
        assert_eq!(bucket_of(u64::MAX), 255);
    }

    #[test]
    fn percent_encoding() {
        assert_eq!(pct_encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
        assert_eq!(pct_encode("safe-_.~"), "safe-_.~");
    }
}
