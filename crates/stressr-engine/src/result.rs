//! Run results: what one agent writes, and what `merge` combines.
//!
//! A result holds raw, mergeable histograms (not just percentiles), so results
//! from several machines combine exactly. The `ensure` checks are evaluated on
//! the combined data, so the merged verdict is the authoritative one.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;
use stressr_metrics::{Recorder, Summary};
use stressr_script::Ensure;

pub const FORMAT: &str = "stressr-result/1";

/// Which slice of the arrivals an agent ran. `index` is 1-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShardInfo {
    pub index: u32,
    pub count: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ThresholdSpec {
    /// `min`, `median`, `p75`, `p90`, `p95`, `p99`, `p999` or `max`.
    pub metric: String,
    pub max_ms: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EnsureSpec {
    pub thresholds: Vec<ThresholdSpec>,
    pub max_error_rate: Option<f64>,
}

impl EnsureSpec {
    pub fn from_script(e: &Ensure) -> Self {
        use stressr_script::LatencyMetric::*;
        EnsureSpec {
            thresholds: e
                .thresholds
                .iter()
                .map(|t| ThresholdSpec {
                    metric: match t.metric {
                        Min => "min",
                        Median => "median",
                        P75 => "p75",
                        P90 => "p90",
                        P95 => "p95",
                        P99 => "p99",
                        P999 => "p999",
                        Max => "max",
                    }
                    .to_string(),
                    max_ms: t.max_ms,
                })
                .collect(),
            max_error_rate: e.max_error_rate,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunResult {
    #[serde(default)]
    pub format: String,
    pub wall_seconds: f64,
    pub planned_arrivals: u64,
    /// Empty for an unsharded run.
    pub shards: Vec<ShardInfo>,
    pub start_unix_ms: Option<u64>,
    pub ensure: EnsureSpec,
    pub overall: Recorder,
    pub by_label: BTreeMap<String, Recorder>,
    pub failed: u64,
    pub expect_failures: u64,
    pub capture_failures: u64,
    pub missing_vars: u64,
    /// Hook functions that threw, never finished or timed out.
    #[serde(default)]
    pub hook_errors: u64,
    /// Why transport-level requests failed ("connection refused", "timed out", ...), with counts.
    #[serde(default)]
    pub error_causes: BTreeMap<String, u64>,
    /// Totals from `ctx.count(name, n)` calls in hooks.
    #[serde(default)]
    pub counters: BTreeMap<String, f64>,
    pub vus_started: u64,
    pub vus_completed: u64,
    pub vus_aborted: u64,
    /// The run was stopped before its planned end.
    #[serde(default)]
    pub stopped_early: bool,
}

pub struct EnsureCheck {
    pub name: String,
    pub limit: f64,
    pub actual: f64,
    pub passed: bool,
}

pub struct ScriptReport {
    pub wall: Duration,
    pub planned_arrivals: u64,
    pub vus_started: u64,
    pub vus_completed: u64,
    pub vus_aborted: u64,
    pub requests: u64,
    pub failed_requests: u64,
    pub expect_failures: u64,
    pub capture_failures: u64,
    /// `{{ variable }}` references that had no value at run time.
    pub missing_vars: u64,
    pub hook_errors: u64,
    pub stopped_early: bool,
    /// Transport failure causes, most common first.
    pub error_causes: Vec<(String, u64)>,
    /// Custom counters from hooks, by name.
    pub counters: Vec<(String, f64)>,
    pub error_rate_pct: f64,
    pub overall: Summary,
    pub by_label: Vec<(String, Summary)>,
    pub checks: Vec<EnsureCheck>,
    pub shards: Vec<ShardInfo>,
    /// Shard numbers that were expected (from the shard count) but are absent.
    pub missing_shards: Vec<u32>,
}

impl ScriptReport {
    /// True when every `ensure` check passed.
    pub fn passed(&self) -> bool {
        self.checks.iter().all(|c| c.passed)
    }

    /// Per-request summary by label (the step `name`, or `METHOD url`).
    pub fn label(&self, name: &str) -> Option<&Summary> {
        self.by_label.iter().find(|(k, _)| k == name).map(|(_, s)| s)
    }
}

impl RunResult {
    /// Adds counts and histograms from `o` with no compatibility checks.
    pub(crate) fn absorb(&mut self, o: &RunResult) {
        self.overall.merge(&o.overall);
        for (k, v) in &o.by_label {
            self.by_label.entry(k.clone()).or_default().merge(v);
        }
        self.failed += o.failed;
        self.expect_failures += o.expect_failures;
        self.capture_failures += o.capture_failures;
        self.missing_vars += o.missing_vars;
        self.hook_errors += o.hook_errors;
        for (k, v) in &o.error_causes {
            *self.error_causes.entry(k.clone()).or_default() += v;
        }
        self.stopped_early |= o.stopped_early;
        for (k, v) in &o.counters {
            *self.counters.entry(k.clone()).or_default() += v;
        }
        self.vus_started += o.vus_started;
        self.vus_completed += o.vus_completed;
        self.vus_aborted += o.vus_aborted;
        self.planned_arrivals += o.planned_arrivals;
        self.wall_seconds = self.wall_seconds.max(o.wall_seconds);
        self.start_unix_ms = match (self.start_unix_ms, o.start_unix_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }

    /// Combines another agent's result into this one, refusing results that
    /// cannot be combined meaningfully.
    pub fn merge(&mut self, o: &RunResult) -> Result<(), String> {
        if self.ensure != o.ensure {
            return Err("results were produced with different `ensure` settings".into());
        }
        if self.shards.is_empty() != o.shards.is_empty() {
            return Err("cannot merge a sharded result with an unsharded one".into());
        }
        if let (Some(a), Some(b)) = (self.shards.first(), o.shards.first()) {
            if a.count != b.count {
                return Err(format!("results come from different shard counts ({} vs {})", a.count, b.count));
            }
        }
        for s in &o.shards {
            if self.shards.contains(s) {
                return Err(format!("shard {}/{} appears more than once", s.index, s.count));
            }
        }
        self.absorb(o);
        self.shards.extend(o.shards.iter().copied());
        self.shards.sort_by_key(|s| s.index);
        Ok(())
    }

    pub fn missing_shards(&self) -> Vec<u32> {
        let Some(first) = self.shards.first() else { return Vec::new() };
        (1..=first.count).filter(|i| !self.shards.iter().any(|s| s.index == *i)).collect()
    }

    pub fn to_json(&self) -> String {
        let mut r = self.clone();
        r.format = FORMAT.to_string();
        serde_json::to_string_pretty(&r).expect("serializable")
    }

    pub fn from_json(s: &str) -> Result<RunResult, String> {
        let r: RunResult = serde_json::from_str(s).map_err(|e| format!("not a valid result file: {e}"))?;
        if r.format != FORMAT {
            return Err(format!("unsupported result format `{}` (expected `{FORMAT}`)", r.format));
        }
        Ok(r)
    }

    /// Evaluates the `ensure` settings against the (possibly merged) data.
    pub fn report(&self) -> ScriptReport {
        let wall = Duration::from_secs_f64(self.wall_seconds);
        let requests = self.overall.count();
        let error_rate_pct = if requests == 0 { 0.0 } else { 100.0 * self.failed as f64 / requests as f64 };

        let mut checks = Vec::new();
        for t in &self.ensure.thresholds {
            let us = match t.metric.as_str() {
                "min" => self.overall.corrected_min_us(),
                "median" => self.overall.corrected_quantile_us(0.50),
                "p75" => self.overall.corrected_quantile_us(0.75),
                "p90" => self.overall.corrected_quantile_us(0.90),
                "p95" => self.overall.corrected_quantile_us(0.95),
                "p99" => self.overall.corrected_quantile_us(0.99),
                "p999" => self.overall.corrected_quantile_us(0.999),
                _ => self.overall.corrected_max_us(),
            };
            let actual = us as f64 / 1000.0;
            checks.push(EnsureCheck {
                name: format!("http.response_time.{}", t.metric),
                limit: t.max_ms,
                actual,
                passed: actual <= t.max_ms,
            });
        }
        if let Some(max) = self.ensure.max_error_rate {
            checks.push(EnsureCheck {
                name: "maxErrorRate (%)".into(),
                limit: max,
                actual: error_rate_pct,
                passed: error_rate_pct <= max,
            });
        }

        ScriptReport {
            wall,
            planned_arrivals: self.planned_arrivals,
            vus_started: self.vus_started,
            vus_completed: self.vus_completed,
            vus_aborted: self.vus_aborted,
            requests,
            failed_requests: self.failed,
            expect_failures: self.expect_failures,
            capture_failures: self.capture_failures,
            missing_vars: self.missing_vars,
            hook_errors: self.hook_errors,
            stopped_early: self.stopped_early,
            error_causes: {
                let mut v: Vec<(String, u64)> = self.error_causes.iter().map(|(k, n)| (k.clone(), *n)).collect();
                v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                v
            },
            counters: self.counters.iter().map(|(k, v)| (k.clone(), *v)).collect(),
            error_rate_pct,
            overall: self.overall.summary(wall),
            by_label: self.by_label.iter().map(|(k, v)| (k.clone(), v.summary(wall))).collect(),
            checks,
            shards: self.shards.clone(),
            missing_shards: self.missing_shards(),
        }
    }
}
