//! Files on disk: scenarios, runs, baselines and schedules.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use stressr_engine::result::RunResult;

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Letters, digits, `.`, `_` and `-`, at most 64, not starting with a dot. Safe as a file name.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Run ids are millisecond timestamps.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.chars().all(|c| c.is_ascii_digit())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meta {
    pub id: String,
    pub scenario: String,
    pub environment: Option<String>,
    pub target: Option<String>,
    /// `manual` or `schedule`.
    pub trigger: String,
    pub started_unix_ms: u64,
    /// `running`, `done` or `error`.
    pub state: String,
    pub error: Option<String>,
    pub passed: Option<bool>,
    pub has_checks: bool,
    pub stopped_early: bool,
    pub wall_secs: f64,
    pub requests: u64,
    pub rps: f64,
    pub p50_us: u64,
    pub p99_us: u64,
    pub error_pct: f64,
}

impl Meta {
    pub fn new(id: &str, scenario: &str, trigger: &str) -> Meta {
        Meta {
            id: id.to_string(),
            scenario: scenario.to_string(),
            environment: None,
            target: None,
            trigger: trigger.to_string(),
            started_unix_ms: now_ms(),
            state: "running".into(),
            error: None,
            passed: None,
            has_checks: false,
            stopped_early: false,
            wall_secs: 0.0,
            requests: 0,
            rps: 0.0,
            p50_us: 0,
            p99_us: 0,
            error_pct: 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sample {
    pub t: f64,
    pub rps: f64,
    pub p99_ms: f64,
    pub in_flight: usize,
    pub requests: u64,
    pub failed: u64,
}

#[derive(Serialize, Deserialize)]
pub struct Saved {
    pub meta: Meta,
    pub samples: Vec<Sample>,
    pub result: RunResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Schedule {
    pub id: String,
    pub scenario: String,
    pub environment: Option<String>,
    pub every_secs: u64,
    pub last_run_unix_ms: u64,
}

pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn open(root: &Path) -> Result<Store, String> {
        for d in ["scenarios", "runs"] {
            std::fs::create_dir_all(root.join(d))
                .map_err(|e| format!("cannot create {}: {e}", root.join(d).display()))?;
        }
        Ok(Store { root: root.to_path_buf() })
    }

    pub fn scenarios_dir(&self) -> PathBuf {
        self.root.join("scenarios")
    }

    fn scenario_path(&self, name: &str) -> PathBuf {
        self.scenarios_dir().join(format!("{name}.yml"))
    }

    pub fn list_scenarios(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.scenarios_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".yml")).map(str::to_string))
            .filter(|n| valid_name(n))
            .collect();
        v.sort();
        v
    }

    pub fn read_scenario(&self, name: &str) -> Option<String> {
        if !valid_name(name) {
            return None;
        }
        std::fs::read_to_string(self.scenario_path(name)).ok()
    }

    pub fn write_scenario(&self, name: &str, yaml: &str) -> Result<(), String> {
        write_atomic(&self.scenario_path(name), yaml.as_bytes())
    }

    pub fn delete_scenario(&self, name: &str) -> bool {
        valid_name(name) && std::fs::remove_file(self.scenario_path(name)).is_ok()
    }

    fn run_path(&self, id: &str) -> PathBuf {
        self.root.join("runs").join(format!("{id}.run.json"))
    }

    fn meta_path(&self, id: &str) -> PathBuf {
        self.root.join("runs").join(format!("{id}.meta.json"))
    }

    pub fn run_exists(&self, id: &str) -> bool {
        valid_id(id) && self.meta_path(id).exists()
    }

    pub fn save_run(&self, saved: &Saved) -> Result<(), String> {
        let id = &saved.meta.id;
        let body = serde_json::to_vec(saved).map_err(|e| e.to_string())?;
        write_atomic(&self.run_path(id), &body)?;
        self.save_meta(&saved.meta)
    }

    /// A run that never produced a result (it failed to start).
    pub fn save_meta(&self, meta: &Meta) -> Result<(), String> {
        let body = serde_json::to_vec(meta).map_err(|e| e.to_string())?;
        write_atomic(&self.meta_path(&meta.id), &body)
    }

    pub fn load_meta(&self, id: &str) -> Option<Meta> {
        if !valid_id(id) {
            return None;
        }
        serde_json::from_slice(&std::fs::read(self.meta_path(id)).ok()?).ok()
    }

    pub fn load_run(&self, id: &str) -> Option<Saved> {
        if !valid_id(id) {
            return None;
        }
        serde_json::from_slice(&std::fs::read(self.run_path(id)).ok()?).ok()
    }

    /// Finished runs, newest first.
    pub fn list_runs(&self) -> Vec<Meta> {
        let mut v: Vec<Meta> = std::fs::read_dir(self.root.join("runs"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_str().is_some_and(|n| n.ends_with(".meta.json")))
            .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
            .collect();
        v.sort_by(|a: &Meta, b: &Meta| b.id.len().cmp(&a.id.len()).then_with(|| b.id.cmp(&a.id)));
        v
    }

    pub fn delete_run(&self, id: &str) {
        if valid_id(id) {
            let _ = std::fs::remove_file(self.run_path(id));
            let _ = std::fs::remove_file(self.meta_path(id));
        }
    }

    pub fn baselines(&self) -> BTreeMap<String, String> {
        read_json(&self.root.join("baselines.json")).unwrap_or_default()
    }

    pub fn save_baselines(&self, b: &BTreeMap<String, String>) -> Result<(), String> {
        write_atomic(&self.root.join("baselines.json"), &serde_json::to_vec_pretty(b).map_err(|e| e.to_string())?)
    }

    pub fn schedules(&self) -> Vec<Schedule> {
        read_json(&self.root.join("schedules.json")).unwrap_or_default()
    }

    pub fn save_schedules(&self, s: &[Schedule]) -> Result<(), String> {
        write_atomic(&self.root.join("schedules.json"), &serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?)
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Writes to a temporary file and renames it, so a crash never leaves half a file.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_ids_cannot_escape_the_folder() {
        for bad in ["", ".hidden", "../x", "a/b", "a\\b", "a b", "x:y", &"a".repeat(65)] {
            assert!(!valid_name(bad), "{bad:?} should be refused");
        }
        for good in ["checkout", "api-v2", "run_1.final"] {
            assert!(valid_name(good));
        }
        assert!(valid_id("1797340817907"));
        assert!(!valid_id("../1") && !valid_id("") && !valid_id("12a"));
    }

    #[test]
    fn scenarios_round_trip() {
        let dir = std::env::temp_dir().join(format!("stressr-store-test-{}", now_ms()));
        let s = Store::open(&dir).unwrap();
        assert!(s.read_scenario("a").is_none());
        s.write_scenario("a", "x: 1").unwrap();
        s.write_scenario("b", "y: 2").unwrap();
        assert_eq!(s.list_scenarios(), vec!["a", "b"]);
        assert_eq!(s.read_scenario("a").as_deref(), Some("x: 1"));
        assert!(s.read_scenario("../a").is_none());
        assert!(s.delete_scenario("a"));
        assert_eq!(s.list_scenarios(), vec!["b"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
