//! Runs a scenario on a background thread and lets the UI poll its state.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use stressr_engine::result::RunResult;
use stressr_engine::scenario::{Progress, ScriptOptions};

use crate::store::Sample;

#[derive(Default)]
struct Shared {
    progress: Option<Progress>,
    samples: Vec<Sample>,
    done: Option<Result<Box<RunResult>, String>>,
}

pub struct Run {
    cancel: Arc<AtomicBool>,
    shared: Arc<Mutex<Shared>>,
}

pub enum Polled {
    Running(Option<Progress>, Vec<Sample>),
    Done(Result<Box<RunResult>, String>, Vec<Sample>),
}

/// Where a scenario comes from.
#[derive(Clone)]
pub enum Source {
    File(PathBuf),
    /// Scenario text built by the app (the quick test form).
    Text(String),
}

impl Source {
    fn read(&self) -> Result<(String, PathBuf), String> {
        match self {
            Source::File(path) => {
                let src = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                Ok((src, base_dir(path)))
            }
            Source::Text(src) => Ok((src.clone(), PathBuf::from("."))),
        }
    }
}

impl Run {
    pub fn start(source: Source, target: Option<String>, environment: Option<String>) -> Run {
        let cancel = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (c, s) = (cancel.clone(), shared.clone());
        std::thread::spawn(move || {
            let outcome = execute(&source, target, environment.as_deref(), c, s.clone());
            s.lock().unwrap().done = Some(outcome.map(Box::new));
        });
        Run { cancel, shared }
    }

    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn stopping(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn poll(&self) -> Polled {
        let mut s = self.shared.lock().unwrap();
        match s.done.take() {
            Some(d) => Polled::Done(d, s.samples.clone()),
            None => Polled::Running(s.progress.clone(), s.samples.clone()),
        }
    }
}

/// Reads and parses a scenario, checks its hooks file, and returns it with any warnings.
pub fn load(source: &Source, environment: Option<&str>) -> Result<(stressr_script::Script, Vec<String>), String> {
    let (src, base) = source.read()?;
    let parsed = stressr_script::parse_with_environment(&src, environment).map_err(|e| e.to_string())?;
    stressr_engine::scenario::check_hooks(&parsed.script, &base).map_err(|e| e.to_string())?;
    Ok((parsed.script, parsed.warnings))
}

fn base_dir(path: &Path) -> PathBuf {
    path.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
}

fn execute(
    source: &Source,
    target: Option<String>,
    environment: Option<&str>,
    cancel: Arc<AtomicBool>,
    shared: Arc<Mutex<Shared>>,
) -> Result<RunResult, String> {
    let (script, _) = load(source, environment)?;
    let base = source.read()?.1;
    let sh = shared.clone();
    let progress: stressr_engine::scenario::ProgressFn = Arc::new(move |p: &Progress| {
        let mut s = sh.lock().unwrap();
        s.samples.push(Sample {
            t: p.elapsed.as_secs_f64(),
            rps: p.rps,
            p99_ms: p.p99_ms.unwrap_or(0.0),
            in_flight: p.in_flight,
            requests: p.requests,
            failed: p.failed,
        });
        s.progress = Some(p.clone());
    });
    let opts = ScriptOptions {
        base_dir: base,
        target,
        progress: Some(progress),
        cancel: Some(cancel),
        ..ScriptOptions::default()
    };
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|e| e.to_string())?;
    rt.block_on(stressr_engine::scenario::run_script_result(&script, opts)).map_err(|e| e.to_string())
}
