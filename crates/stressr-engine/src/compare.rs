//! Compare two runs: what changed, and did it change more than allowed.

use crate::result::ScriptReport;

/// Limits for a comparison. Every limit is optional; a missing one is not checked.
#[derive(Debug, Clone, Default)]
pub struct Limits {
    /// p99 may grow by at most this many percent.
    pub max_p99_pct: Option<f64>,
    /// p50 may grow by at most this many percent.
    pub max_p50_pct: Option<f64>,
    /// The error rate may grow by at most this many percentage points.
    pub max_error_pts: Option<f64>,
    /// Throughput may fall by at most this many percent.
    pub max_throughput_drop_pct: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Count,
    PerSecond,
    Percent,
    Millis,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub name: String,
    pub unit: Unit,
    pub base: f64,
    pub candidate: f64,
    /// Percent change, or percentage points for the error rate. `None` when the baseline is 0.
    pub change: Option<f64>,
    pub lower_is_better: bool,
    /// Moved the wrong way by more than noise (2%).
    pub worse: bool,
    /// Moved the right way by more than noise.
    pub better: bool,
    /// Went past one of the limits.
    pub breached: bool,
}

#[derive(Debug, Clone)]
pub struct Comparison {
    pub rows: Vec<Row>,
    /// p99 per request label: (label, base, candidate). A side is `None` if the request is absent from that run.
    pub requests: Vec<(String, Option<f64>, Option<f64>)>,
    /// Human-readable descriptions of every breached limit.
    pub breaches: Vec<String>,
}

impl Comparison {
    pub fn passed(&self) -> bool {
        self.breaches.is_empty()
    }
}

const NOISE_PCT: f64 = 2.0;

fn ms(us: u64) -> f64 {
    us as f64 / 1000.0
}

fn row(name: &str, unit: Unit, base: f64, candidate: f64, lower_is_better: bool, points: bool) -> Row {
    let change = if points {
        Some(candidate - base)
    } else if base > 0.0 {
        Some((candidate - base) / base * 100.0)
    } else {
        None
    };
    // Judge direction on the same scale the change is shown on.
    let (worse, better) = match change {
        Some(c) => {
            let big = if points { c.abs() >= 0.05 } else { c.abs() >= NOISE_PCT };
            let up = c > 0.0;
            (big && (up == lower_is_better), big && (up != lower_is_better))
        }
        // Something appeared from nothing: bad when lower is better (new latency or errors).
        None => (candidate > 0.0 && lower_is_better, candidate > 0.0 && !lower_is_better),
    };
    Row { name: name.to_string(), unit, base, candidate, change, lower_is_better, worse, better, breached: false }
}

/// Compares `candidate` against `base`.
pub fn compare(base: &ScriptReport, candidate: &ScriptReport, limits: &Limits) -> Comparison {
    let (b, c) = (&base.overall.corrected, &candidate.overall.corrected);
    let mut rows = vec![
        row("Requests", Unit::Count, base.requests as f64, candidate.requests as f64, false, false),
        row("Throughput", Unit::PerSecond, base.overall.rps, candidate.overall.rps, false, false),
        row("Error rate", Unit::Percent, base.error_rate_pct, candidate.error_rate_pct, true, true),
        row("p50", Unit::Millis, ms(b.p50_us), ms(c.p50_us), true, false),
        row("p90", Unit::Millis, ms(b.p90_us), ms(c.p90_us), true, false),
        row("p99", Unit::Millis, ms(b.p99_us), ms(c.p99_us), true, false),
        row("p99.9", Unit::Millis, ms(b.p999_us), ms(c.p999_us), true, false),
        row("max", Unit::Millis, ms(b.max_us), ms(c.max_us), true, false),
    ];

    let mut breaches = Vec::new();
    let mut check = |name: &str, limit: Option<f64>, want: &dyn Fn(&Row) -> Option<f64>, verb: &str, suffix: &str| {
        let Some(limit) = limit else { return };
        if let Some(r) = rows.iter_mut().find(|r| r.name == name) {
            match want(r) {
                Some(got) if got > limit => {
                    r.breached = true;
                    breaches.push(format!(
                        "{name} {verb} {got:.1}{suffix} (limit {limit:.1}{suffix}): {:.2} -> {:.2}",
                        r.base, r.candidate
                    ));
                }
                // From zero there is no percentage; any real latency from nothing counts.
                None if r.lower_is_better && r.base == 0.0 && r.candidate > 0.0 => {
                    r.breached = true;
                    breaches.push(format!("{name} went from 0 to {:.2} (limit {limit:.1}{suffix})", r.candidate));
                }
                _ => {}
            }
        }
    };
    check("p99", limits.max_p99_pct, &|r| r.change, "grew by", "%");
    check("p50", limits.max_p50_pct, &|r| r.change, "grew by", "%");
    check("Error rate", limits.max_error_pts, &|r| r.change, "grew by", " points");
    check("Throughput", limits.max_throughput_drop_pct, &|r| r.change.map(|c| -c), "fell by", "%");

    let mut names: Vec<&String> = base.by_label.iter().map(|(n, _)| n).collect();
    for (n, _) in &candidate.by_label {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    let requests = names
        .into_iter()
        .map(|n| {
            (
                n.clone(),
                base.label(n).map(|s| ms(s.corrected.p99_us)),
                candidate.label(n).map(|s| ms(s.corrected.p99_us)),
            )
        })
        .collect();

    Comparison { rows, requests, breaches }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::RunResult;

    /// A report built from a recorded latency (ms) repeated `n` times, with `failed` of them failing.
    fn report(latency_ms: u64, n: u64, failed: u64) -> ScriptReport {
        let mut r = RunResult { wall_seconds: 10.0, failed, ..RunResult::default() };
        for _ in 0..n {
            r.overall.record_response(
                200,
                std::time::Duration::from_millis(latency_ms),
                std::time::Duration::from_millis(latency_ms),
            );
        }
        r.report()
    }

    #[test]
    fn slower_run_is_worse_and_breaches_the_limit() {
        let base = report(100, 200, 0);
        let slow = report(150, 200, 0);
        let c = compare(&base, &slow, &Limits { max_p99_pct: Some(20.0), ..Limits::default() });
        let p99 = c.rows.iter().find(|r| r.name == "p99").unwrap();
        assert!(p99.worse && !p99.better && p99.breached);
        assert!(p99.change.unwrap() > 40.0);
        assert!(!c.passed());
    }

    #[test]
    fn faster_run_is_better_and_passes() {
        let c = compare(
            &report(100, 200, 0),
            &report(80, 200, 0),
            &Limits { max_p99_pct: Some(20.0), ..Limits::default() },
        );
        assert!(c.rows.iter().find(|r| r.name == "p99").unwrap().better);
        assert!(c.passed());
    }

    #[test]
    fn noise_is_not_a_change() {
        let c = compare(&report(100, 200, 0), &report(101, 200, 0), &Limits::default());
        let p99 = c.rows.iter().find(|r| r.name == "p99").unwrap();
        assert!(!p99.worse && !p99.better);
    }

    #[test]
    fn new_errors_are_counted_in_points() {
        let c = compare(
            &report(100, 200, 0),
            &report(100, 200, 20),
            &Limits { max_error_pts: Some(5.0), ..Limits::default() },
        );
        let e = c.rows.iter().find(|r| r.name == "Error rate").unwrap();
        assert!((e.change.unwrap() - 10.0).abs() < 0.01, "{:?}", e.change);
        assert!(e.worse && e.breached);
        assert!(!c.passed());
    }

    #[test]
    fn without_limits_nothing_breaches() {
        let c = compare(&report(100, 200, 0), &report(500, 200, 100), &Limits::default());
        assert!(c.passed());
    }
}
