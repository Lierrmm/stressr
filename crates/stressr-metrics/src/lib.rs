//! Latency metrics built on HdrHistogram.
//!
//! Two histograms are kept per run:
//! * `corrected`: measured from the *intended* start time (coordinated-omission safe)
//! * `service`:   measured from the moment the request was actually sent
//!
//! A large gap between the two means the system under test (or the load
//! generator) could not keep up with the requested arrival rate.

use base64::{engine::general_purpose::STANDARD, Engine};
use hdrhistogram::serialization::{Deserializer, Serializer, V2DeflateSerializer};
use hdrhistogram::Histogram;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

/// Histogram range: 1 microsecond .. 10 minutes, 3 significant digits.
const MAX_US: u64 = 600_000_000;

#[derive(Clone, Debug)]
pub struct Recorder {
    corrected: Histogram<u64>,
    service: Histogram<u64>,
    status: BTreeMap<u16, u64>,
    errors: u64,
}

impl Default for Recorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Recorder {
    pub fn new() -> Self {
        Self {
            corrected: Histogram::new_with_bounds(1, MAX_US, 3).expect("valid bounds"),
            service: Histogram::new_with_bounds(1, MAX_US, 3).expect("valid bounds"),
            status: BTreeMap::new(),
            errors: 0,
        }
    }

    pub fn record_response(&mut self, status: u16, corrected: Duration, service: Duration) {
        let _ = self.corrected.record(to_us(corrected));
        let _ = self.service.record(to_us(service));
        *self.status.entry(status).or_insert(0) += 1;
    }

    pub fn record_error(&mut self, corrected: Duration) {
        let _ = self.corrected.record(to_us(corrected));
        self.errors += 1;
    }

    /// Merge another recorder into this one (used for per-worker and per-agent aggregation).
    pub fn merge(&mut self, other: &Recorder) {
        let _ = self.corrected.add(&other.corrected);
        let _ = self.service.add(&other.service);
        for (k, v) in &other.status {
            *self.status.entry(*k).or_insert(0) += v;
        }
        self.errors += other.errors;
    }

    /// Number of recorded samples (responses plus errors).
    pub fn count(&self) -> u64 {
        self.corrected.len()
    }

    /// Corrected (from intended start) latency at quantile `q` in 0.0..=1.0, in microseconds.
    pub fn corrected_quantile_us(&self, q: f64) -> u64 {
        self.corrected.value_at_quantile(q)
    }

    pub fn corrected_min_us(&self) -> u64 {
        self.corrected.min()
    }

    pub fn corrected_max_us(&self) -> u64 {
        self.corrected.max()
    }

    pub fn summary(&self, wall: Duration) -> Summary {
        let total = self.corrected.len();
        Summary {
            requests: total,
            errors: self.errors,
            rps: total as f64 / wall.as_secs_f64().max(f64::EPSILON),
            status: self.status.clone(),
            corrected: LatencyStats::from(&self.corrected),
            service: LatencyStats::from(&self.service),
        }
    }
}

fn to_us(d: Duration) -> u64 {
    (d.as_micros() as u64).clamp(1, MAX_US)
}

#[derive(Debug, Clone)]
pub struct LatencyStats {
    pub min_us: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub p999_us: u64,
    pub max_us: u64,
    pub mean_us: f64,
}

impl LatencyStats {
    fn from(h: &Histogram<u64>) -> Self {
        Self {
            min_us: h.min(),
            p50_us: h.value_at_quantile(0.50),
            p90_us: h.value_at_quantile(0.90),
            p99_us: h.value_at_quantile(0.99),
            p999_us: h.value_at_quantile(0.999),
            max_us: h.max(),
            mean_us: h.mean(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Summary {
    pub requests: u64,
    pub errors: u64,
    pub rps: f64,
    pub status: BTreeMap<u16, u64>,
    pub corrected: LatencyStats,
    pub service: LatencyStats,
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "requests: {}   errors: {}   achieved rps: {:.1}", self.requests, self.errors, self.rps)?;
        write!(f, "status:  ")?;
        for (k, v) in &self.status {
            write!(f, " {k}={v}")?;
        }
        writeln!(f)?;
        let row = |f: &mut fmt::Formatter<'_>, name: &str, s: &LatencyStats| {
            writeln!(
                f,
                "{name:<22} p50 {:>8}  p90 {:>8}  p99 {:>8}  p99.9 {:>8}  max {:>8}",
                ms(s.p50_us),
                ms(s.p90_us),
                ms(s.p99_us),
                ms(s.p999_us),
                ms(s.max_us)
            )
        };
        row(f, "latency (corrected)", &self.corrected)?;
        row(f, "latency (service)", &self.service)
    }
}

fn ms(us: u64) -> String {
    format!("{:.2}ms", us as f64 / 1000.0)
}

/// Wire form of a [`Recorder`]: histograms are HdrHistogram V2 (deflate) + base64,
/// so results from different machines merge exactly.
#[derive(Serialize, Deserialize)]
struct Snapshot {
    corrected: String,
    service: String,
    status: BTreeMap<u16, u64>,
    errors: u64,
}

fn encode(h: &Histogram<u64>) -> String {
    let mut buf = Vec::new();
    V2DeflateSerializer::new().serialize(h, &mut buf).expect("serialize to memory");
    STANDARD.encode(buf)
}

fn decode(s: &str) -> Result<Histogram<u64>, String> {
    let bytes = STANDARD.decode(s).map_err(|e| format!("invalid base64 histogram: {e}"))?;
    Deserializer::new().deserialize(&mut std::io::Cursor::new(bytes)).map_err(|e| format!("invalid histogram: {e}"))
}

impl Serialize for Recorder {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Snapshot {
            corrected: encode(&self.corrected),
            service: encode(&self.service),
            status: self.status.clone(),
            errors: self.errors,
        }
        .serialize(s)
    }
}

impl<'de> Deserialize<'de> for Recorder {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let snap = Snapshot::deserialize(d)?;
        Ok(Recorder {
            corrected: decode(&snap.corrected).map_err(D::Error::custom)?,
            service: decode(&snap.service).map_err(D::Error::custom)?,
            status: snap.status,
            errors: snap.errors,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_adds_counts() {
        let mut a = Recorder::new();
        let mut b = Recorder::new();
        a.record_response(200, Duration::from_millis(5), Duration::from_millis(4));
        b.record_response(200, Duration::from_millis(7), Duration::from_millis(6));
        b.record_error(Duration::from_millis(9));
        a.merge(&b);
        let s = a.summary(Duration::from_secs(1));
        assert_eq!(s.requests, 3);
        assert_eq!(s.errors, 1);
        assert_eq!(s.status[&200], 2);
    }

    #[test]
    fn serde_roundtrip_is_lossless_and_mergeable() {
        let mut a = Recorder::new();
        for ms in [1u64, 2, 3, 50, 900] {
            a.record_response(200, Duration::from_millis(ms), Duration::from_millis(ms / 2 + 1));
        }
        a.record_response(503, Duration::from_millis(7), Duration::from_millis(7));
        a.record_error(Duration::from_millis(30));

        let json = serde_json::to_string(&a).unwrap();
        let b: Recorder = serde_json::from_str(&json).unwrap();
        let (sa, sb) = (a.summary(Duration::from_secs(1)), b.summary(Duration::from_secs(1)));
        assert_eq!(sa.requests, sb.requests);
        assert_eq!(sa.errors, sb.errors);
        assert_eq!(sa.status, sb.status);
        assert_eq!(sa.corrected.p99_us, sb.corrected.p99_us);
        assert_eq!(sa.service.max_us, sb.service.max_us);

        // merging a deserialized copy doubles the counts
        let mut c = b.clone();
        c.merge(&b);
        assert_eq!(c.count(), a.count() * 2);
        assert_eq!(c.corrected_max_us(), a.corrected_max_us());
    }

    #[test]
    fn rejects_corrupt_histograms() {
        assert!(serde_json::from_str::<Recorder>(r#"{"corrected":"!!!","service":"","status":{},"errors":0}"#).is_err());
    }
}
