//! Saved runs and remembered form values, kept as JSON under the user's data folder.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use stressr_engine::result::RunResult;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sample {
    pub t: f64,
    pub rps: f64,
    pub p99_ms: f64,
    pub in_flight: usize,
    pub requests: u64,
    pub failed: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Meta {
    pub id: String,
    pub label: String,
    pub started_unix_ms: u64,
    pub wall_secs: f64,
    pub requests: u64,
    pub rps: f64,
    pub p99_us: u64,
    pub error_pct: f64,
    pub passed: bool,
    pub has_checks: bool,
    pub stopped_early: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Saved {
    pub meta: Meta,
    pub samples: Vec<Sample>,
    pub result: RunResult,
}

pub fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("STRESSR_DATA_DIR") {
        return PathBuf::from(d);
    }
    if let Ok(a) = std::env::var("APPDATA") {
        return PathBuf::from(a).join("stressr");
    }
    if let Ok(h) = std::env::var("HOME") {
        return PathBuf::from(h).join(".stressr");
    }
    PathBuf::from(".stressr")
}

fn runs_dir() -> PathBuf {
    data_dir().join("runs")
}

pub fn save(s: &Saved) -> std::io::Result<()> {
    let dir = runs_dir();
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(format!("{}.run.json", s.meta.id)), serde_json::to_vec(s)?)?;
    std::fs::write(dir.join(format!("{}.meta.json", s.meta.id)), serde_json::to_vec(&s.meta)?)
}

/// Newest first.
pub fn list() -> Vec<Meta> {
    let mut out: Vec<Meta> = std::fs::read_dir(runs_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".meta.json"))
        .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
        .collect();
    out.sort_by_key(|m: &Meta| std::cmp::Reverse(m.started_unix_ms));
    out
}

pub fn load(id: &str) -> Result<Saved, String> {
    let bytes = std::fs::read(runs_dir().join(format!("{id}.run.json"))).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

pub fn delete(id: &str) {
    let dir = runs_dir();
    let _ = std::fs::remove_file(dir.join(format!("{id}.run.json")));
    let _ = std::fs::remove_file(dir.join(format!("{id}.meta.json")));
}

/// Last-used form values.
#[derive(Default, Serialize, Deserialize)]
pub struct Settings {
    pub site: String,
    pub rate: String,
    pub duration: String,
    pub ramp: String,
    pub think: String,
    pub max_error: String,
    pub p99: String,
    pub scenario_path: String,
}

pub fn load_settings() -> Option<Settings> {
    serde_json::from_slice(&std::fs::read(data_dir().join("settings.json")).ok()?).ok()
}

pub fn save_settings(s: &Settings) {
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(b) = serde_json::to_vec_pretty(s) {
        let _ = std::fs::write(dir.join("settings.json"), b);
    }
}
