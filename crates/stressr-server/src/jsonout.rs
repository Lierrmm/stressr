//! JSON shapes for reports and comparisons.

use serde_json::{json, Value};
use stressr_engine::compare::{Comparison, Unit};
use stressr_engine::result::ScriptReport;
use stressr_metrics::{LatencyStats, Summary};

fn ms(us: u64) -> f64 {
    us as f64 / 1000.0
}

fn stats(s: &LatencyStats) -> Value {
    json!({
        "min_ms": ms(s.min_us), "p50_ms": ms(s.p50_us), "p90_ms": ms(s.p90_us),
        "p99_ms": ms(s.p99_us), "p999_ms": ms(s.p999_us), "max_ms": ms(s.max_us),
        "mean_ms": s.mean_us / 1000.0,
    })
}

fn summary(s: &Summary) -> Value {
    let status: serde_json::Map<String, Value> = s.status.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
    json!({
        "requests": s.requests, "errors": s.errors, "rps": s.rps, "status": status,
        "corrected": stats(&s.corrected), "service": stats(&s.service),
    })
}

pub fn report(r: &ScriptReport) -> Value {
    json!({
        "wall_secs": r.wall.as_secs_f64(),
        "planned_arrivals": r.planned_arrivals,
        "vus_started": r.vus_started, "vus_completed": r.vus_completed, "vus_aborted": r.vus_aborted,
        "requests": r.requests, "failed_requests": r.failed_requests,
        "expect_failures": r.expect_failures, "capture_failures": r.capture_failures,
        "missing_vars": r.missing_vars, "hook_errors": r.hook_errors,
        "stopped_early": r.stopped_early,
        "error_rate_pct": r.error_rate_pct,
        "error_causes": r.error_causes.iter().map(|(c, n)| json!({"cause": c, "count": n})).collect::<Vec<_>>(),
        "overall": summary(&r.overall),
        "by_label": r.by_label.iter().map(|(n, s)| {
            let mut v = summary(s);
            v["name"] = json!(n);
            v
        }).collect::<Vec<_>>(),
        "checks": r.checks.iter().map(|c| json!({
            "name": c.name, "limit": c.limit, "actual": c.actual, "passed": c.passed
        })).collect::<Vec<_>>(),
        "passed": r.passed(),
    })
}

pub fn comparison(c: &Comparison) -> Value {
    json!({
        "passed": c.passed(),
        "breaches": c.breaches,
        "rows": c.rows.iter().map(|r| json!({
            "name": r.name,
            "unit": match r.unit { Unit::Count => "count", Unit::PerSecond => "per_second", Unit::Percent => "percent", Unit::Millis => "ms" },
            "base": r.base, "candidate": r.candidate, "change": r.change,
            "lower_is_better": r.lower_is_better,
            "worse": r.worse, "better": r.better, "breached": r.breached,
        })).collect::<Vec<_>>(),
        "requests": c.requests.iter().map(|(n, b, c)| json!({"name": n, "base_p99_ms": b, "candidate_p99_ms": c})).collect::<Vec<_>>(),
    })
}
