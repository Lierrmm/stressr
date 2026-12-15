use crate::duration::parse_duration;
use crate::model::*;
use serde::Deserialize;
use serde_norway::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, thiserror::Error)]
pub enum ScriptError {
    /// Malformed YAML, or a field that is unknown / has the wrong type.
    /// The message includes line and column.
    #[error("{0}")]
    Yaml(String),
    #[error("{path}: {message}")]
    Invalid { path: String, message: String },
}

fn invalid<T>(path: impl Into<String>, message: impl Into<String>) -> Result<T, ScriptError> {
    Err(ScriptError::Invalid { path: path.into(), message: message.into() })
}

#[derive(Debug)]
pub struct Parsed {
    pub script: Script,
    /// Non-fatal problems, e.g. a `{{variable}}` that is never defined.
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Raw (serde) layer: strict, mirrors the YAML.
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(untagged)]
enum Scalar {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl Scalar {
    fn into_string(self) -> String {
        match self {
            Scalar::Str(s) => s,
            Scalar::Int(i) => i.to_string(),
            Scalar::Float(f) => f.to_string(),
            Scalar::Bool(b) => b.to_string(),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany<T> {
    One(T),
    Many(Vec<T>),
}

impl<T> OneOrMany<T> {
    fn into_vec(self) -> Vec<T> {
        match self {
            OneOrMany::One(t) => vec![t],
            OneOrMany::Many(v) => v,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScript {
    config: RawConfig,
    scenarios: Vec<RawScenario>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawConfig {
    target: String,
    phases: Vec<RawPhase>,
    variables: Option<BTreeMap<String, OneOrMany<Scalar>>>,
    defaults: Option<RawDefaults>,
    http: Option<RawHttp>,
    payload: Option<OneOrMany<RawPayload>>,
    ensure: Option<RawEnsure>,
    /// Validated in `scan`; only no-op plugins get this far.
    plugins: Option<Value>,
    hooks: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDefaults {
    headers: Option<BTreeMap<String, Scalar>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawHttp {
    timeout: Option<Value>,
    follow_redirect: Option<bool>,
    max_redirects: Option<u32>,
    cookies: Option<bool>,
    http2: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawPayload {
    path: String,
    fields: Vec<String>,
    skip_header: Option<bool>,
    order: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawEnsure {
    thresholds: Option<Vec<BTreeMap<String, f64>>>,
    max_error_rate: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawPhase {
    name: Option<String>,
    duration: Option<Value>,
    arrival_rate: Option<f64>,
    ramp_to: Option<f64>,
    arrival_count: Option<u64>,
    pause: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScenario {
    name: Option<String>,
    weight: Option<u32>,
    flow: Vec<RawStep>,
    setup: Option<OneOrMany<String>>,
    teardown: Option<OneOrMany<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStep {
    get: Option<RawRequest>,
    post: Option<RawRequest>,
    put: Option<RawRequest>,
    patch: Option<RawRequest>,
    delete: Option<RawRequest>,
    head: Option<RawRequest>,
    think: Option<Value>,
    log: Option<String>,
    call: Option<String>,
    #[serde(rename = "loop")]
    loop_steps: Option<Vec<RawStep>>,
    count: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawRequest {
    url: String,
    name: Option<String>,
    headers: Option<BTreeMap<String, Scalar>>,
    qs: Option<BTreeMap<String, Scalar>>,
    json: Option<Value>,
    body: Option<String>,
    form: Option<BTreeMap<String, Scalar>>,
    form_data: Option<BTreeMap<String, RawFormPart>>,
    capture: Option<OneOrMany<RawCapture>>,
    expect: Option<OneOrMany<BTreeMap<String, Value>>>,
    follow_redirect: Option<bool>,
    cookie: Option<BTreeMap<String, Scalar>>,
    before: Option<OneOrMany<String>>,
    after: Option<OneOrMany<String>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawFormPart {
    Text(Scalar),
    File(RawFile),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawFile {
    from_file: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCapture {
    json: Option<String>,
    header: Option<String>,
    regex: Option<String>,
    group: Option<usize>,
    #[serde(rename = "as")]
    as_name: String,
    strict: Option<bool>,
}

// ---------------------------------------------------------------------------
// Unsupported-feature scan: friendly errors for known options that are not implemented yet.
// ---------------------------------------------------------------------------

const UNSUPPORTED_CONFIG: &[&str] =
    &["processor", "engines", "tls", "ws", "socketio", "playwright", "grpc", "includeFiles"];
const UNSUPPORTED_SCENARIO: &[&str] = &["engine", "beforeScenario", "afterScenario", "onError"];
const UNSUPPORTED_STEP: &[&str] = &["function", "ifTrue", "parallel", "emit", "connect", "send", "think_random"];
const UNSUPPORTED_REQUEST: &[&str] =
    &["beforeRequest", "afterResponse", "ifTrue", "auth", "gzip", "match", "capture_all"];
const UNSUPPORTED_LOOP: &[&str] = &["over", "whileTrue"];
const UNSUPPORTED_PHASE: &[&str] = &["maxVusers", "arrivalCount_per"];

fn unsupported(path: &str, key: &str, what: &str) -> ScriptError {
    ScriptError::Invalid { path: path.to_string(), message: format!("{what} `{key}` is not supported yet") }
}

/// Deep merge with lodash `_.merge` semantics: mappings merge by key, sequences merge by
/// index, anything else is replaced.
fn merge_value(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Mapping(b), Value::Mapping(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(slot) => merge_value(slot, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (Value::Sequence(b), Value::Sequence(o)) => {
            for (i, v) in o.iter().enumerate() {
                match b.get_mut(i) {
                    Some(slot) => merge_value(slot, v),
                    None => b.push(v.clone()),
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// Plugins that only switch on something stressr always does.
fn scan_plugins(plugins: &Value) -> Result<(), ScriptError> {
    let Some(map) = plugins.as_mapping() else {
        return invalid("config.plugins", "must be a mapping of plugin name to options");
    };
    for (name, opts) in map {
        let name = name.as_str().unwrap_or("?");
        let allowed: &[&str] = match name {
            // `expect` checks are always evaluated here; failures count as failed requests.
            "expect" => &["reportFailuresAsErrors"],
            // Results are always broken down by request name.
            "metrics-by-endpoint" => &[],
            // The legacy form of `config.ensure`, with `min`/`max`/`median`/`p95`/`p99` shorthands.
            "ensure" => &["thresholds", "maxErrorRate", "min", "max", "median", "p95", "p99"],
            _ => return Err(unsupported("config.plugins", name, "plugin")),
        };
        if let Some(o) = opts.as_mapping() {
            for k in o.keys().filter_map(Value::as_str) {
                if !allowed.contains(&k) {
                    return Err(unsupported(&format!("config.plugins.{name}"), k, "plugin option"));
                }
            }
        } else if !opts.is_null() {
            return invalid(format!("config.plugins.{name}"), "must be a mapping of options");
        }
    }
    Ok(())
}

fn scan(root: &Value) -> Result<(), ScriptError> {
    let Some(config) = root.get("config").and_then(Value::as_mapping) else { return Ok(()) };
    if let Some(p) = config.get("plugins") {
        scan_plugins(p)?;
    }
    for k in UNSUPPORTED_CONFIG {
        if config.contains_key(*k) {
            return Err(unsupported("config", k, "option"));
        }
    }
    if let Some(phases) = config.get("phases").and_then(Value::as_sequence) {
        for (i, p) in phases.iter().enumerate() {
            for k in UNSUPPORTED_PHASE {
                if p.get(*k).is_some() {
                    return Err(unsupported(&format!("config.phases[{i}]"), k, "phase option"));
                }
            }
        }
    }
    if let Some(scenarios) = root.get("scenarios").and_then(Value::as_sequence) {
        for (i, s) in scenarios.iter().enumerate() {
            let sp = format!("scenarios[{i}]");
            for k in UNSUPPORTED_SCENARIO {
                if s.get(*k).is_some() {
                    return Err(unsupported(&sp, k, "scenario option"));
                }
            }
            if let Some(flow) = s.get("flow").and_then(Value::as_sequence) {
                scan_steps(flow, &format!("{sp}.flow"))?;
            }
        }
    }
    Ok(())
}

fn scan_steps(steps: &[Value], path: &str) -> Result<(), ScriptError> {
    for (i, step) in steps.iter().enumerate() {
        let sp = format!("{path}[{i}]");
        for k in UNSUPPORTED_STEP {
            if step.get(*k).is_some() {
                return Err(unsupported(&sp, k, "step"));
            }
        }
        for k in UNSUPPORTED_LOOP {
            if step.get(*k).is_some() {
                return Err(unsupported(&sp, k, "loop option"));
            }
        }
        for method in ["get", "post", "put", "patch", "delete", "head"] {
            if let Some(req) = step.get(method) {
                for k in UNSUPPORTED_REQUEST {
                    if req.get(*k).is_some() {
                        return Err(unsupported(&format!("{sp}.{method}"), k, "request option"));
                    }
                }
            }
        }
        if let Some(inner) = step.get("loop").and_then(Value::as_sequence) {
            scan_steps(inner, &format!("{sp}.loop"))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

pub fn parse(src: &str) -> Result<Parsed, ScriptError> {
    parse_with_environment(src, None)
}

/// Parse a script, first merging `config.environments.<name>` over `config` when an
/// environment is selected (a deep merge: mappings merge by key, lists by index). Environments that are
/// not selected are ignored.
pub fn parse_with_environment(src: &str, environment: Option<&str>) -> Result<Parsed, ScriptError> {
    let mut value: Value = serde_norway::from_str(src).map_err(|e| ScriptError::Yaml(e.to_string()))?;
    let mut notes = Vec::new();
    // Re-serialising loses line numbers in later errors, so only do it when environments are involved.
    let mut rewritten: Option<String> = None;
    if let Some(cfg) = value.get_mut("config").and_then(Value::as_mapping_mut) {
        if let Some(envs) = cfg.remove("environments") {
            let envs = envs.as_mapping().cloned().ok_or_else(|| ScriptError::Invalid {
                path: "config.environments".into(),
                message: "must be a mapping of environment name to config overrides".into(),
            })?;
            match environment {
                Some(name) => {
                    let Some(over) = envs.get(name) else {
                        let known: Vec<&str> = envs.keys().filter_map(Value::as_str).collect();
                        return invalid(
                            "config.environments",
                            format!("no environment `{name}` (this script defines: {})", known.join(", ")),
                        );
                    };
                    let mut base = Value::Mapping(std::mem::take(cfg));
                    merge_value(&mut base, over);
                    if let Value::Mapping(m) = base {
                        *cfg = m;
                    }
                }
                None => {
                    let names: Vec<&str> = envs.keys().filter_map(Value::as_str).collect();
                    notes.push(format!(
                        "script defines environments ({}); none selected, so none applied (use --environment)",
                        names.join(", ")
                    ));
                }
            }
            rewritten = Some(serde_norway::to_string(&value).map_err(|e| ScriptError::Yaml(e.to_string()))?);
        }
    } else if environment.is_some() {
        return invalid("config.environments", "an environment was selected but the script has no config");
    }
    if environment.is_some() && rewritten.is_none() {
        return invalid("config.environments", "an environment was selected but the script defines none");
    }
    let src = rewritten.as_deref().unwrap_or(src);
    scan(&value)?;
    let raw: RawScript = serde_norway::from_str(src).map_err(|e| ScriptError::Yaml(e.to_string()))?;

    let config = convert_config(raw.config)?;
    if raw.scenarios.is_empty() {
        return invalid("scenarios", "at least one scenario is required");
    }

    let mut vars = Vars { dynamic: config.hooks.is_some(), ..Vars::default() };
    vars.known.extend(config.variables.keys().cloned());
    if let Some(p) = &config.payload {
        vars.known.extend(p.fields.iter().cloned());
    }

    let mut scenarios = Vec::new();
    for (i, s) in raw.scenarios.into_iter().enumerate() {
        scenarios.push(convert_scenario(s, i, &mut vars)?);
    }

    let script = Script { config, scenarios };
    if script.config.hooks.is_none() {
        if let Some(name) = script.hook_names().into_iter().next() {
            return invalid(
                "config.hooks",
                format!("the scenarios call hook `{name}` but `config.hooks` is not set (point it at a .js file)"),
            );
        }
    }
    let mut warnings = notes;
    warnings.extend(vars.warnings);
    Ok(Parsed { script, warnings })
}

// ---------------------------------------------------------------------------
// Conversion + validation
// ---------------------------------------------------------------------------

fn convert_config(c: RawConfig) -> Result<Config, ScriptError> {
    if !(c.target.starts_with("http://") || c.target.starts_with("https://")) || c.target.contains(char::is_whitespace)
    {
        return invalid("config.target", "must be an http:// or https:// URL, e.g. https://example.com");
    }
    if c.phases.is_empty() {
        return invalid("config.phases", "at least one phase is required");
    }
    let phases = c
        .phases
        .into_iter()
        .enumerate()
        .map(|(i, p)| convert_phase(p, &format!("config.phases[{i}]")))
        .collect::<Result<Vec<_>, _>>()?;

    let variables = c
        .variables
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| (k, v.into_vec().into_iter().map(Scalar::into_string).collect()))
        .collect();

    let default_headers =
        c.defaults.and_then(|d| d.headers).unwrap_or_default().into_iter().map(|(k, v)| (k, v.into_string())).collect();

    let raw_http = c.http.unwrap_or(RawHttp {
        timeout: None,
        follow_redirect: None,
        max_redirects: None,
        cookies: None,
        http2: None,
    });
    let timeout = match raw_http.timeout {
        Some(v) => Some(
            parse_duration(&v).map_err(|m| ScriptError::Invalid { path: "config.http.timeout".into(), message: m })?,
        ),
        None => None,
    };
    let dflt = HttpOptions::default();
    let http = HttpOptions {
        follow_redirects: raw_http.follow_redirect.unwrap_or(dflt.follow_redirects),
        max_redirects: raw_http.max_redirects.unwrap_or(dflt.max_redirects),
        cookies: raw_http.cookies.unwrap_or(dflt.cookies),
        http2: raw_http.http2.unwrap_or(dflt.http2),
    };
    if http.max_redirects > 50 {
        return invalid("config.http.maxRedirects", "must be 50 or less");
    }

    let payload = match c.payload {
        None => None,
        Some(p) => {
            let mut v = p.into_vec();
            if v.len() > 1 {
                return invalid("config.payload", "multiple payload files are not supported yet");
            }
            let p = v.remove(0);
            if p.fields.is_empty() {
                return invalid("config.payload.fields", "must list at least one field");
            }
            let order = match p.order.as_deref() {
                None | Some("random") => PayloadOrder::Random,
                Some("sequence") => PayloadOrder::Sequence,
                Some(o) => {
                    return invalid("config.payload.order", format!("`{o}` is not valid, use `random` or `sequence`"))
                }
            };
            Some(Payload { path: p.path, fields: p.fields, skip_header: p.skip_header.unwrap_or(false), order })
        }
    };

    let raw_ensure = match (c.ensure, c.plugins.as_ref().and_then(|p| p.get("ensure"))) {
        (Some(e), _) => Some(e),
        // `config.ensure` wins; otherwise the ensure plugin's options are the checks.
        (None, Some(p)) if !p.is_null() => Some(ensure_from_plugin(p)?),
        _ => None,
    };
    let ensure = convert_ensure(raw_ensure)?;

    let hooks = match c.hooks {
        Some(h) => {
            let lower = h.to_ascii_lowercase();
            if !(lower.ends_with(".js") || lower.ends_with(".mjs")) {
                return invalid(
                    "config.hooks",
                    "must be a .js or .mjs file (TypeScript and other formats are not supported)",
                );
            }
            Some(h)
        }
        None => None,
    };
    Ok(Config { target: c.target, phases, variables, default_headers, timeout, http, hooks, payload, ensure })
}

fn convert_phase(p: RawPhase, path: &str) -> Result<Phase, ScriptError> {
    let dur = |v: &Value, field: &str| {
        parse_duration(v).map_err(|m| ScriptError::Invalid { path: format!("{path}.{field}"), message: m })
    };

    if let Some(pause) = &p.pause {
        if p.arrival_rate.is_some() || p.arrival_count.is_some() || p.ramp_to.is_some() || p.duration.is_some() {
            return invalid(path, "`pause` cannot be combined with other phase fields");
        }
        let d = dur(pause, "pause")?;
        return Ok(Phase { name: p.name, duration: d, kind: PhaseKind::Pause });
    }

    let Some(duration_v) = &p.duration else {
        return invalid(path, "`duration` is required");
    };
    let duration = dur(duration_v, "duration")?;
    if duration.is_zero() {
        return invalid(format!("{path}.duration"), "must be greater than zero");
    }

    let kind = match (p.arrival_rate, p.arrival_count, p.ramp_to) {
        (Some(_), Some(_), _) => return invalid(path, "use either `arrivalRate` or `arrivalCount`, not both"),
        (None, Some(_), Some(_)) => return invalid(path, "`rampTo` requires `arrivalRate`"),
        (None, None, Some(_)) => return invalid(path, "`rampTo` requires `arrivalRate`"),
        (None, None, None) => return invalid(path, "needs `arrivalRate`, `arrivalCount`, or `pause`"),
        (None, Some(count), None) => {
            if count == 0 {
                return invalid(format!("{path}.arrivalCount"), "must be greater than zero");
            }
            PhaseKind::Count { count }
        }
        (Some(rate), None, None) => {
            if !(rate.is_finite() && rate > 0.0) {
                return invalid(format!("{path}.arrivalRate"), "must be greater than zero");
            }
            PhaseKind::Constant { rate }
        }
        (Some(from), None, Some(to)) => {
            if !(from.is_finite() && to.is_finite() && from >= 0.0 && to >= 0.0 && (from > 0.0 || to > 0.0)) {
                return invalid(path, "`arrivalRate` and `rampTo` must be zero or positive, and not both zero");
            }
            PhaseKind::Ramp { from, to }
        }
    };
    Ok(Phase { name: p.name, duration, kind })
}

fn ensure_from_plugin(p: &Value) -> Result<RawEnsure, ScriptError> {
    let bad = |m: String| ScriptError::Invalid { path: "config.plugins.ensure".into(), message: m };
    let mut thresholds: Vec<BTreeMap<String, f64>> = match p.get("thresholds") {
        Some(t) => serde_norway::from_value(t.clone()).map_err(|e| bad(format!("thresholds: {e}")))?,
        None => Vec::new(),
    };
    for k in ["min", "max", "median", "p95", "p99"] {
        if let Some(v) = p.get(k) {
            let ms = v.as_f64().ok_or_else(|| bad(format!("`{k}` must be a number of milliseconds")))?;
            thresholds.push(BTreeMap::from([(format!("http.response_time.{k}"), ms)]));
        }
    }
    let max_error_rate = match p.get("maxErrorRate") {
        Some(v) => Some(v.as_f64().ok_or_else(|| bad("`maxErrorRate` must be a number (percent)".into()))?),
        None => None,
    };
    Ok(RawEnsure { thresholds: Some(thresholds), max_error_rate })
}

fn convert_ensure(e: Option<RawEnsure>) -> Result<Ensure, ScriptError> {
    let Some(e) = e else { return Ok(Ensure::default()) };
    let mut thresholds = Vec::new();
    for (i, entry) in e.thresholds.unwrap_or_default().into_iter().enumerate() {
        for (key, max_ms) in entry {
            let path = format!("config.ensure.thresholds[{i}]");
            let Some(metric) = key.strip_prefix("http.response_time.") else {
                return invalid(path, format!("metric `{key}` is not supported, use `http.response_time.<min|median|p75|p90|p95|p99|p999|max>`"));
            };
            let metric = match metric {
                "min" => LatencyMetric::Min,
                "median" | "p50" => LatencyMetric::Median,
                "p75" => LatencyMetric::P75,
                "p90" => LatencyMetric::P90,
                "p95" => LatencyMetric::P95,
                "p99" => LatencyMetric::P99,
                "p999" => LatencyMetric::P999,
                "max" => LatencyMetric::Max,
                other => return invalid(path, format!("unknown latency metric `{other}`")),
            };
            if !(max_ms.is_finite() && max_ms > 0.0) {
                return invalid(path, "threshold must be a positive number of milliseconds");
            }
            thresholds.push(Threshold { metric, max_ms });
        }
    }
    if let Some(r) = e.max_error_rate {
        if !(0.0..=100.0).contains(&r) {
            return invalid("config.ensure.maxErrorRate", "must be between 0 and 100 (percent)");
        }
    }
    Ok(Ensure { thresholds, max_error_rate: e.max_error_rate })
}

fn convert_scenario(s: RawScenario, idx: usize, vars: &mut Vars) -> Result<Scenario, ScriptError> {
    let path = format!("scenarios[{idx}]");
    let weight = s.weight.unwrap_or(1);
    if weight == 0 {
        return invalid(format!("{path}.weight"), "must be at least 1");
    }
    if s.flow.is_empty() {
        return invalid(format!("{path}.flow"), "must contain at least one step");
    }
    // Each scenario starts from the config-level variables only.
    let base = vars.known.clone();
    let flow = convert_steps(s.flow, &format!("{path}.flow"), vars)?;
    vars.known = base;
    let hooks = |v: Option<OneOrMany<String>>, key: &str| -> Result<Vec<String>, ScriptError> {
        let names = v.map(OneOrMany::into_vec).unwrap_or_default();
        for n in &names {
            check_hook_name(n, &format!("{path}.{key}"))?;
        }
        Ok(names)
    };
    Ok(Scenario {
        name: s.name,
        weight,
        flow,
        setup: hooks(s.setup, "setup")?,
        teardown: hooks(s.teardown, "teardown")?,
    })
}

fn convert_steps(steps: Vec<RawStep>, path: &str, vars: &mut Vars) -> Result<Vec<Step>, ScriptError> {
    steps.into_iter().enumerate().map(|(i, s)| convert_step(s, &format!("{path}[{i}]"), vars)).collect()
}

fn convert_step(s: RawStep, path: &str, vars: &mut Vars) -> Result<Step, ScriptError> {
    let requests: Vec<(Method, RawRequest, &str)> = [
        (Method::Get, s.get, "get"),
        (Method::Post, s.post, "post"),
        (Method::Put, s.put, "put"),
        (Method::Patch, s.patch, "patch"),
        (Method::Delete, s.delete, "delete"),
        (Method::Head, s.head, "head"),
    ]
    .into_iter()
    .filter_map(|(m, r, n)| r.map(|r| (m, r, n)))
    .collect();

    let actions = requests.len()
        + s.think.is_some() as usize
        + s.loop_steps.is_some() as usize
        + s.log.is_some() as usize
        + s.call.is_some() as usize;
    if actions != 1 {
        return invalid(
            path,
            if actions == 0 {
                "step needs one of: get, post, put, patch, delete, head, think, log, call, loop"
            } else {
                "a step can have only one action; put each request in its own list item"
            },
        );
    }
    if s.count.is_some() && s.loop_steps.is_none() {
        return invalid(format!("{path}.count"), "`count` is only valid together with `loop`");
    }

    if let Some((method, raw, name)) = requests.into_iter().next() {
        return Ok(Step::Request(Box::new(convert_request(method, raw, &format!("{path}.{name}"), vars)?)));
    }
    if let Some(name) = s.call {
        check_hook_name(&name, &format!("{path}.call"))?;
        return Ok(Step::Call(name));
    }
    if let Some(message) = s.log {
        check_text(&message, &format!("{path}.log"), vars)?;
        return Ok(Step::Log(message));
    }
    if let Some(t) = s.think {
        let d = parse_duration(&t).map_err(|m| ScriptError::Invalid { path: format!("{path}.think"), message: m })?;
        return Ok(Step::Think(d));
    }
    let inner = s.loop_steps.expect("exactly one action");
    if inner.is_empty() {
        return invalid(format!("{path}.loop"), "must contain at least one step");
    }
    let count = s.count.unwrap_or(1);
    if count == 0 {
        return invalid(format!("{path}.count"), "must be at least 1");
    }
    let steps = convert_steps(inner, &format!("{path}.loop"), vars)?;
    Ok(Step::Loop { count, steps })
}

fn convert_request(method: Method, r: RawRequest, path: &str, vars: &mut Vars) -> Result<Request, ScriptError> {
    let url_ok = r.url.starts_with("http://")
        || r.url.starts_with("https://")
        || r.url.starts_with('/')
        || r.url.starts_with("{{");
    if !url_ok || strip_templates(&r.url).contains(char::is_whitespace) {
        return invalid(format!("{path}.url"), "must be an absolute URL or a path starting with `/`");
    }

    let bodies = r.json.is_some() as u8 + r.body.is_some() as u8 + r.form.is_some() as u8 + r.form_data.is_some() as u8;
    if bodies > 1 {
        return invalid(path, "use only one of `json`, `body`, `form`, `formData`");
    }
    let body = if let Some(j) = r.json {
        let j = serde_json::to_value(&j)
            .map_err(|e| ScriptError::Invalid { path: format!("{path}.json"), message: e.to_string() })?;
        Body::Json(j)
    } else if let Some(t) = r.body {
        Body::Text(t)
    } else if let Some(f) = r.form {
        Body::Form(f.into_iter().map(|(k, v)| (k, v.into_string())).collect())
    } else if let Some(f) = r.form_data {
        if f.is_empty() {
            return invalid(format!("{path}.formData"), "must contain at least one field");
        }
        Body::Multipart(
            f.into_iter()
                .map(|(k, v)| {
                    let part = match v {
                        RawFormPart::Text(t) => FormPart::Text(t.into_string()),
                        RawFormPart::File(f) => FormPart::File(f.from_file),
                    };
                    (k, part)
                })
                .collect(),
        )
    } else {
        Body::None
    };

    let strs = |m: Option<BTreeMap<String, Scalar>>| -> BTreeMap<String, String> {
        m.unwrap_or_default().into_iter().map(|(k, v)| (k, v.into_string())).collect()
    };
    let headers = strs(r.headers);
    let query = strs(r.qs);

    let capture = r
        .capture
        .map(OneOrMany::into_vec)
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(i, c)| convert_capture(c, &format!("{path}.capture[{i}]")))
        .collect::<Result<Vec<_>, _>>()?;

    let expect = r
        .expect
        .map(OneOrMany::into_vec)
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(i, e)| convert_expect(e, &format!("{path}.expect[{i}]")))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();

    let cookie = strs(r.cookie);
    let hook_list = |v: Option<OneOrMany<String>>, key: &str| -> Result<Vec<String>, ScriptError> {
        let names = v.map(OneOrMany::into_vec).unwrap_or_default();
        for n in &names {
            check_hook_name(n, &format!("{path}.{key}"))?;
        }
        Ok(names)
    };
    let before = hook_list(r.before, "before")?;
    let after = hook_list(r.after, "after")?;
    let req = Request {
        method,
        url: r.url,
        name: r.name,
        headers,
        query,
        body,
        capture,
        expect,
        follow_redirect: r.follow_redirect,
        cookie,
        before,
        after,
    };
    check_request_vars(&req, path, vars)?;
    for c in &req.capture {
        vars.known.insert(c.name.clone());
    }
    Ok(req)
}

fn check_hook_name(name: &str, path: &str) -> Result<(), ScriptError> {
    let mut chars = name.chars();
    let ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if ok {
        Ok(())
    } else {
        invalid(path, format!("`{name}` is not a function name (use the name of an exported function, e.g. `sign`)"))
    }
}

fn convert_capture(c: RawCapture, path: &str) -> Result<Capture, ScriptError> {
    let given = c.json.is_some() as u8 + c.header.is_some() as u8 + c.regex.is_some() as u8;
    if given != 1 {
        return invalid(path, "needs exactly one of `json`, `header`, `regex`");
    }
    if c.as_name.trim().is_empty() {
        return invalid(format!("{path}.as"), "variable name must not be empty");
    }
    if c.group.is_some() && c.regex.is_none() {
        return invalid(format!("{path}.group"), "`group` is only valid with `regex`");
    }
    let from = if let Some(j) = c.json {
        if let Err(m) = crate::jsonpath::JsonPath::parse(&j) {
            return invalid(format!("{path}.json"), m);
        }
        CaptureSource::Json(j)
    } else if let Some(h) = c.header {
        if h.trim().is_empty() {
            return invalid(format!("{path}.header"), "header name must not be empty");
        }
        CaptureSource::Header(h)
    } else {
        let pattern = c.regex.expect("exactly one source");
        if !pattern.contains("{{") {
            if let Err(e) = regex::Regex::new(&pattern) {
                return invalid(format!("{path}.regex"), format!("invalid regular expression: {e}"));
            }
        }
        CaptureSource::Regex { pattern, group: c.group.unwrap_or(0) }
    };
    Ok(Capture { from, name: c.as_name, strict: c.strict.unwrap_or(true) })
}

fn convert_expect(map: BTreeMap<String, Value>, path: &str) -> Result<Vec<Expectation>, ScriptError> {
    let mut out = Vec::new();
    for (key, v) in map {
        let p = format!("{path}.{key}");
        let bad = |m: &str| invalid::<Vec<Expectation>>(&p, m);
        let e = match key.as_str() {
            "statusCode" => {
                let codes: Vec<u16> = match &v {
                    Value::Number(n) => n.as_u64().and_then(|n| u16::try_from(n).ok()).into_iter().collect(),
                    Value::Sequence(s) => s
                        .iter()
                        .filter_map(|x| x.as_u64().and_then(|n| u16::try_from(n).ok()))
                        .collect(),
                    _ => Vec::new(),
                };
                let expected = if v.is_sequence() { v.as_sequence().map_or(0, Vec::len) } else { 1 };
                if codes.is_empty() || codes.len() != expected || codes.iter().any(|c| !(100..=599).contains(c)) {
                    return bad("expected a status code (100-599) or a list of them");
                }
                Expectation::StatusCode(codes)
            }
            "contentType" => match v.as_str() {
                Some(s) if !s.is_empty() => Expectation::ContentType(s.to_string()),
                _ => return bad("expected a non-empty string, e.g. json"),
            },
            "hasProperty" => match v.as_str() {
                Some(s) if !s.is_empty() => Expectation::HasProperty(s.to_string()),
                _ => return bad("expected a property name"),
            },
            "equals" => match v.as_sequence() {
                Some(s) if s.len() == 2 => {
                    let f = |x: &Value| match x {
                        Value::String(s) => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        Value::Bool(b) => Some(b.to_string()),
                        _ => None,
                    };
                    match (f(&s[0]), f(&s[1])) {
                        (Some(a), Some(b)) => Expectation::Equals(a, b),
                        _ => return bad("values must be strings, numbers or booleans"),
                    }
                }
                _ => return bad("expected a list of exactly two values"),
            },
            "matchesRegexp" => match v.as_str() {
                Some(s) if !s.is_empty() => {
                    // A pattern with `{{ }}` can only be checked once it is filled in.
                    if !s.contains("{{") {
                        if let Err(e) = regex::Regex::new(s) {
                            return bad(&format!("invalid regular expression: {e}"));
                        }
                    }
                    Expectation::MatchesRegexp(s.to_string())
                }
                _ => return bad("expected a regular expression"),
            },
            other => {
                return invalid(
                    path,
                    format!("expectation `{other}` is not supported yet (supported: statusCode, contentType, hasProperty, equals, matchesRegexp)"),
                )
            }
        };
        out.push(e);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Template variables: `{{ name }}`
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Vars {
    known: BTreeSet<String>,
    warnings: Vec<String>,
    /// Hooks can set any variable, so undefined-variable warnings would be wrong.
    dynamic: bool,
}

/// Remove `{{ ... }}` regions (and an unterminated trailing `{{ ...`) so that
/// whitespace inside a template isn't mistaken for whitespace in the URL.
fn strip_templates(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("}}") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn walk_json_strings(v: &serde_json::Value, f: &mut dyn FnMut(&str)) {
    match v {
        serde_json::Value::String(s) => f(s),
        serde_json::Value::Array(a) => a.iter().for_each(|x| walk_json_strings(x, f)),
        serde_json::Value::Object(o) => o.values().for_each(|x| walk_json_strings(x, f)),
        _ => {}
    }
}

fn check_request_vars(req: &Request, path: &str, vars: &mut Vars) -> Result<(), ScriptError> {
    let mut texts: Vec<(String, &str)> = vec![(format!("{path}.url"), &req.url)];
    texts.extend(req.headers.iter().map(|(k, v)| (format!("{path}.headers.{k}"), v.as_str())));
    texts.extend(req.query.iter().map(|(k, v)| (format!("{path}.qs.{k}"), v.as_str())));
    match &req.body {
        Body::None => {}
        Body::Text(t) => texts.push((format!("{path}.body"), t)),
        Body::Form(f) => texts.extend(f.iter().map(|(k, v)| (format!("{path}.form.{k}"), v.as_str()))),
        Body::Multipart(f) => texts.extend(f.iter().map(|(k, v)| match v {
            FormPart::Text(t) => (format!("{path}.formData.{k}"), t.as_str()),
            FormPart::File(p) => (format!("{path}.formData.{k}.fromFile"), p.as_str()),
        })),
        Body::Json(j) => {
            let mut found = Vec::new();
            walk_json_strings(j, &mut |s| found.push(s.to_string()));
            for s in found {
                check_text(&s, &format!("{path}.json"), vars)?;
            }
        }
    }
    texts.extend(req.cookie.iter().map(|(k, v)| (format!("{path}.cookie.{k}"), v.as_str())));
    for e in &req.expect {
        match e {
            Expectation::Equals(a, b) => {
                texts.push((format!("{path}.expect.equals"), a));
                texts.push((format!("{path}.expect.equals"), b));
            }
            Expectation::MatchesRegexp(r) => texts.push((format!("{path}.expect.matchesRegexp"), r)),
            _ => {}
        }
    }
    for (p, t) in texts {
        check_text(t, &p, vars)?;
    }
    Ok(())
}

fn check_text(text: &str, path: &str, vars: &mut Vars) -> Result<(), ScriptError> {
    let t = crate::template::Template::parse(text)
        .map_err(|m| ScriptError::Invalid { path: path.to_string(), message: m })?;
    for name in t.vars() {
        if !vars.dynamic && !vars.known.contains(name) {
            vars.warnings.push(format!(
                "{path}: variable `{name}` is not defined by config.variables, payload fields, or an earlier capture"
            ));
        }
    }
    Ok(())
}
