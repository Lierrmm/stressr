//! Arrival schedule: turns phases into the intended start time of each arrival.

use std::time::Duration;
use stressr_script::{Phase, PhaseKind};

#[derive(Debug, Clone)]
struct Plan {
    start: Duration,
    duration: Duration,
    kind: PhaseKind,
    /// Arrivals in this phase.
    count: u64,
    /// Arrivals before this phase.
    first: u64,
}

#[derive(Debug, Clone)]
pub struct Schedule {
    plans: Vec<Plan>,
    total: u64,
}

impl Schedule {
    pub fn new(phases: &[Phase]) -> Schedule {
        let mut plans = Vec::new();
        let (mut start, mut first) = (Duration::ZERO, 0u64);
        for p in phases {
            let count = p.expected_arrivals().round().max(0.0) as u64;
            plans.push(Plan { start, duration: p.duration, kind: p.kind.clone(), count, first });
            start += p.duration;
            first += count;
        }
        Schedule { plans, total: first }
    }

    /// Total number of arrivals.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Highest instantaneous arrival rate (used to size the scheduler pool).
    pub fn peak_rate(&self) -> f64 {
        self.plans
            .iter()
            .map(|p| match p.kind {
                PhaseKind::Constant { rate } => rate,
                PhaseKind::Ramp { from, to } => from.max(to),
                PhaseKind::Count { count } => count as f64 / p.duration.as_secs_f64(),
                PhaseKind::Pause => 0.0,
            })
            .fold(0.0, f64::max)
    }

    /// Offset from run start at which arrival `n` (0-based, across all phases) should begin.
    pub fn time_of(&self, n: u64) -> Duration {
        let plan =
            self.plans.iter().rev().find(|p| p.count > 0 && n >= p.first).expect("arrival index within schedule");
        let k = (n - plan.first) as f64;
        let d = plan.duration.as_secs_f64();
        let t = match plan.kind {
            PhaseKind::Constant { rate } => k / rate,
            PhaseKind::Count { count } => k * d / count as f64,
            PhaseKind::Ramp { from, to } => {
                // Cumulative arrivals N(t) = from*t + a*t^2, a = (to-from)/(2d). Solve N(t) = k.
                let a = (to - from) / (2.0 * d);
                if a.abs() < 1e-12 {
                    k / from
                } else {
                    let disc = (from * from + 4.0 * a * k).max(0.0);
                    (-from + disc.sqrt()) / (2.0 * a)
                }
            }
            PhaseKind::Pause => 0.0,
        };
        plan.start + Duration::from_secs_f64(t.clamp(0.0, d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phase(secs: u64, kind: PhaseKind) -> Phase {
        Phase { name: None, duration: Duration::from_secs(secs), kind }
    }

    #[test]
    fn constant_rate_is_evenly_spaced() {
        let s = Schedule::new(&[phase(10, PhaseKind::Constant { rate: 4.0 })]);
        assert_eq!(s.total(), 40);
        assert_eq!(s.time_of(0), Duration::ZERO);
        assert_eq!(s.time_of(4), Duration::from_secs(1));
        assert!(s.time_of(39) < Duration::from_secs(10));
    }

    #[test]
    fn phases_are_offset_and_pause_is_skipped() {
        let s = Schedule::new(&[
            phase(2, PhaseKind::Constant { rate: 1.0 }),
            phase(5, PhaseKind::Pause),
            phase(2, PhaseKind::Constant { rate: 1.0 }),
        ]);
        assert_eq!(s.total(), 4);
        assert_eq!(s.time_of(1), Duration::from_secs(1));
        assert_eq!(s.time_of(2), Duration::from_secs(7)); // after 2s + 5s pause
    }

    #[test]
    fn ramp_up_accelerates_and_stays_in_bounds() {
        let s = Schedule::new(&[phase(10, PhaseKind::Ramp { from: 0.0, to: 20.0 })]);
        assert_eq!(s.total(), 100);
        let gap_early = s.time_of(1) - s.time_of(0);
        let gap_late = s.time_of(99) - s.time_of(98);
        assert!(gap_late < gap_early, "{gap_early:?} vs {gap_late:?}");
        assert!(s.time_of(99) <= Duration::from_secs(10));
        // monotonic
        let mut prev = Duration::ZERO;
        for n in 0..s.total() {
            let t = s.time_of(n);
            assert!(t >= prev);
            prev = t;
        }
    }

    #[test]
    fn ramp_down_and_flat_ramp() {
        let down = Schedule::new(&[phase(10, PhaseKind::Ramp { from: 20.0, to: 0.0 })]);
        assert_eq!(down.total(), 100);
        assert!(down.time_of(99) <= Duration::from_secs(10));
        let flat = Schedule::new(&[phase(10, PhaseKind::Ramp { from: 5.0, to: 5.0 })]);
        assert_eq!(flat.time_of(5), Duration::from_secs(1));
    }

    #[test]
    fn count_phase_spreads_evenly() {
        let s = Schedule::new(&[phase(10, PhaseKind::Count { count: 5 })]);
        assert_eq!(s.total(), 5);
        assert_eq!(s.time_of(1), Duration::from_secs(2));
    }

    #[test]
    fn peak_rate_picks_highest() {
        let s = Schedule::new(&[
            phase(5, PhaseKind::Constant { rate: 10.0 }),
            phase(5, PhaseKind::Ramp { from: 10.0, to: 300.0 }),
        ]);
        assert_eq!(s.peak_rate(), 300.0);
    }
}
