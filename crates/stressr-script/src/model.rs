use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Script {
    pub config: Config,
    pub scenarios: Vec<Scenario>,
}

/// Protocol behaviour shared by every request (`config.http`).
#[derive(Debug, Clone)]
pub struct HttpOptions {
    /// Follow 3xx responses (default true).
    pub follow_redirects: bool,
    /// Give up after this many redirects in one request (default 10).
    pub max_redirects: u32,
    /// Keep a cookie jar per virtual user (default true).
    pub cookies: bool,
    /// Offer HTTP/2 on HTTPS connections (default false).
    pub http2: bool,
}

impl Default for HttpOptions {
    fn default() -> Self {
        HttpOptions { follow_redirects: true, max_redirects: 10, cookies: true, http2: false }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    /// Base URL, e.g. `https://example.com`.
    pub target: String,
    pub phases: Vec<Phase>,
    /// Variables with one or more candidate values (a value is picked per virtual user).
    pub variables: BTreeMap<String, Vec<String>>,
    pub default_headers: BTreeMap<String, String>,
    pub timeout: Option<Duration>,
    pub http: HttpOptions,
    /// JavaScript file with exported hook functions (path relative to the scenario file).
    pub hooks: Option<String>,
    pub payload: Option<Payload>,
    pub ensure: Ensure,
}

#[derive(Debug, Clone)]
pub struct Phase {
    pub name: Option<String>,
    pub duration: Duration,
    pub kind: PhaseKind,
}

/// Arrivals are new virtual users (one scenario run each) per second.
#[derive(Debug, Clone, PartialEq)]
pub enum PhaseKind {
    Constant {
        rate: f64,
    },
    Ramp {
        from: f64,
        to: f64,
    },
    /// A fixed number of arrivals spread evenly across the duration.
    Count {
        count: u64,
    },
    Pause,
}

impl Phase {
    /// Expected number of scenario arrivals in this phase.
    pub fn expected_arrivals(&self) -> f64 {
        let secs = self.duration.as_secs_f64();
        match self.kind {
            PhaseKind::Constant { rate } => rate * secs,
            PhaseKind::Ramp { from, to } => (from + to) / 2.0 * secs,
            PhaseKind::Count { count } => count as f64,
            PhaseKind::Pause => 0.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Payload {
    pub path: String,
    pub fields: Vec<String>,
    pub skip_header: bool,
    pub order: PayloadOrder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadOrder {
    Random,
    Sequence,
}

#[derive(Debug, Clone, Default)]
pub struct Ensure {
    pub thresholds: Vec<Threshold>,
    /// Maximum allowed error percentage (0-100).
    pub max_error_rate: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Threshold {
    pub metric: LatencyMetric,
    pub max_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatencyMetric {
    Min,
    Median,
    P75,
    P90,
    P95,
    P99,
    P999,
    Max,
}

#[derive(Debug, Clone)]
pub struct Scenario {
    pub name: Option<String>,
    pub weight: u32,
    pub flow: Vec<Step>,
    /// Hooks run when a virtual user starts, before the flow.
    pub setup: Vec<String>,
    /// Hooks run when a virtual user's flow ends (also when it stops early).
    pub teardown: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum Step {
    Request(Box<Request>),
    Think(Duration),
    /// Print a (templated) message, once per time the step runs.
    Log(String),
    /// Run the named hook function.
    Call(String),
    Loop {
        count: u32,
        steps: Vec<Step>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    /// Absolute URL, or a path starting with `/` resolved against `config.target`.
    pub url: String,
    pub name: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
    pub body: Body,
    pub capture: Vec<Capture>,
    pub expect: Vec<Expectation>,
    /// `Some(false)` stops redirects for this request; `None` uses `config.http`.
    pub follow_redirect: Option<bool>,
    /// Cookies to send with this request (and keep in the jar).
    pub cookie: BTreeMap<String, String>,
    /// Hooks that may change the request just before it is sent.
    pub before: Vec<String>,
    /// Hooks that see the final response.
    pub after: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum Body {
    None,
    Json(serde_json::Value),
    Text(String),
    Form(BTreeMap<String, String>),
    /// `multipart/form-data`: text fields and files.
    Multipart(BTreeMap<String, FormPart>),
}

#[derive(Debug, Clone)]
pub enum FormPart {
    Text(String),
    /// Upload this file (path relative to the script's folder).
    File(String),
}

#[derive(Debug, Clone)]
pub struct Capture {
    pub from: CaptureSource,
    pub name: String,
    pub strict: bool,
}

#[derive(Debug, Clone)]
pub enum CaptureSource {
    /// JSONPath, e.g. `$.user.id`.
    Json(String),
    Header(String),
    Regex {
        pattern: String,
        group: usize,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expectation {
    StatusCode(Vec<u16>),
    ContentType(String),
    HasProperty(String),
    Equals(String, String),
    /// The response body (as text) matches this regular expression.
    MatchesRegexp(String),
}

impl Script {
    /// Every hook function name the scenarios refer to.
    pub fn hook_names(&self) -> std::collections::BTreeSet<String> {
        fn walk(steps: &[Step], out: &mut std::collections::BTreeSet<String>) {
            for s in steps {
                match s {
                    Step::Call(n) => {
                        out.insert(n.clone());
                    }
                    Step::Request(r) => out.extend(r.before.iter().chain(&r.after).cloned()),
                    Step::Loop { steps, .. } => walk(steps, out),
                    Step::Think(_) | Step::Log(_) => {}
                }
            }
        }
        let mut out = std::collections::BTreeSet::new();
        for sc in &self.scenarios {
            out.extend(sc.setup.iter().chain(&sc.teardown).cloned());
            walk(&sc.flow, &mut out);
        }
        out
    }

    pub fn total_duration(&self) -> Duration {
        self.config.phases.iter().map(|p| p.duration).sum()
    }

    pub fn expected_arrivals(&self) -> f64 {
        self.config.phases.iter().map(Phase::expected_arrivals).sum()
    }
}
