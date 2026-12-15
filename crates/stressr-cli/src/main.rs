mod timeparse;
use stressr_script::har;

use bytes::Bytes;
use clap::{Parser, Subcommand};
use http_body_util::Full;
use hyper::{server::conn::http1, service::service_fn, Response};
use hyper_util::rt::TokioIo;
use std::{convert::Infallible, time::Duration};
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(name = "stressr", version, about = "Load testing, fast")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a scenario file (.yml/.yaml), or a fixed arrival-rate GET load against a URL
    Run {
        /// Scenario file, or an http:// URL for a quick single-endpoint test
        target: String,
        /// URL mode: requests per second
        #[arg(long, default_value_t = 1000.0)]
        rate: f64,
        /// URL mode: duration in seconds
        #[arg(long, default_value_t = 10)]
        duration: u64,
        /// Max concurrent in-flight requests
        #[arg(long, default_value_t = 1024)]
        max_in_flight: usize,
        /// Scenario mode: override config.target (e.g. run the same file against staging)
        #[arg(long = "target")]
        target_override: Option<String>,
        /// Scenario mode: seed for scenario/variable choice and $random helpers
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Scenario mode: write the result (mergeable histograms + summary) to this JSON file
        #[arg(long)]
        json: Option<std::path::PathBuf>,
        /// Scenario mode: do not print live progress
        #[arg(long, short = 'q')]
        quiet: bool,
        /// Scenario mode: run only this slice of the arrivals, as `k/N` (e.g. 2/4).
        /// Run every shard, then combine with `stressr merge`.
        #[arg(long)]
        shard: Option<String>,
        /// Scenario mode: begin at this time so several agents start together.
        /// Unix epoch seconds or UTC like 2026-12-11T14:30:00Z. Clocks must be synchronised.
        #[arg(long)]
        start_at: Option<String>,
        /// Scenario mode: apply `config.environments.<name>` over `config`
        #[arg(long, short = 'e')]
        environment: Option<String>,
    },
    /// Combine result files from several agents and evaluate `ensure` on the total
    Merge {
        #[arg(required = true, num_args = 1..)]
        files: Vec<std::path::PathBuf>,
        /// Write the merged result to this JSON file
        #[arg(long)]
        json: Option<std::path::PathBuf>,
        /// Give a verdict even if some shards are missing (otherwise exit 2)
        #[arg(long)]
        allow_incomplete: bool,
    },
    /// Compare a run with a baseline run; exit 1 if it got worse than the limits allow
    Compare {
        /// Result file of the good run (from `stressr run --json`)
        base: std::path::PathBuf,
        /// Result file of the run to judge
        candidate: std::path::PathBuf,
        /// Fail if p99 grew by more than this many percent
        #[arg(long)]
        max_p99_pct: Option<f64>,
        /// Fail if p50 grew by more than this many percent
        #[arg(long)]
        max_p50_pct: Option<f64>,
        /// Fail if the error rate grew by more than this many percentage points
        #[arg(long)]
        max_error_pts: Option<f64>,
        /// Fail if throughput fell by more than this many percent
        #[arg(long)]
        max_throughput_drop_pct: Option<f64>,
    },
    /// Run stressr as a shared service with a web dashboard, run history and schedules
    Serve {
        /// Where scenarios, runs and schedules are kept
        #[arg(long, default_value = "./stressr-data")]
        data_dir: std::path::PathBuf,
        /// Address to listen on. Anything other than 127.0.0.1 needs a token.
        #[arg(long, default_value = "127.0.0.1:7070")]
        listen: std::net::SocketAddr,
        /// Shared secret for the API (or set STRESSR_TOKEN)
        #[arg(long, env = "STRESSR_TOKEN", hide_env_values = true)]
        token: Option<String>,
        /// Only allow runs against this host (repeatable; `*.example.com` works)
        #[arg(long = "allow-target")]
        allow_target: Vec<String>,
        /// How many runs may be in progress at once
        #[arg(long, default_value_t = 1)]
        max_concurrent: usize,
        /// Finished runs to keep; older ones are removed
        #[arg(long, default_value_t = 500)]
        keep_runs: usize,
    },
    /// Ask a local `stressr serve` whether it is up (exit 0 if so). For container health checks.
    Healthcheck {
        #[arg(long, default_value_t = 7070)]
        port: u16,
    },
    /// Check a scenario file and print a summary (exit 1 if invalid)
    Validate {
        file: std::path::PathBuf,
        /// Apply `config.environments.<name>` over `config`
        #[arg(long, short = 'e')]
        environment: Option<String>,
    },
    /// Turn a browser recording (HAR file) into a scenario file
    ImportHar {
        /// The .har file (browser dev tools: Network tab > Save all as HAR)
        file: std::path::PathBuf,
        /// Write the scenario here instead of printing it
        #[arg(long, short = 'o')]
        output: Option<std::path::PathBuf>,
        /// Base URL for the scenario (default: the most common origin in the recording)
        #[arg(long)]
        target: Option<String>,
        /// New users per second in the generated phase (edit the file for anything fancier)
        #[arg(long, default_value_t = 1.0)]
        rate: f64,
        /// Seconds the generated phase lasts
        #[arg(long, default_value_t = 60)]
        duration: u64,
        /// Turn the pauses in the recording into `think` steps
        #[arg(long)]
        think: bool,
        /// Longest think step to generate, in seconds
        #[arg(long, default_value_t = 30)]
        max_think: u64,
        /// Keep images, scripts, styles and fonts
        #[arg(long)]
        keep_assets: bool,
        /// Keep requests to other sites (analytics, ads, CDNs)
        #[arg(long)]
        keep_third_party: bool,
    },
    /// Tiny local HTTP server for benchmarking the engine itself
    BenchServer {
        #[arg(long, default_value_t = 8080)]
        port: u16,
        /// Artificial per-request delay in milliseconds
        #[arg(long, default_value_t = 0)]
        delay_ms: u64,
    },
}

#[tokio::main]
async fn main() {
    match Cli::parse().cmd {
        Cmd::Run {
            target,
            rate,
            duration,
            max_in_flight,
            target_override,
            seed,
            json,
            shard,
            start_at,
            quiet,
            environment,
        } => {
            if target.starts_with("http://") || target.starts_with("https://") {
                run_url(target, rate, duration, max_in_flight).await;
            } else {
                std::process::exit(
                    run_scenario(RunArgs {
                        file: target,
                        max_in_flight,
                        target_override,
                        seed,
                        json_out: json,
                        shard,
                        start_at,
                        quiet,
                        environment,
                    })
                    .await,
                );
            }
        }
        Cmd::ImportHar { file, output, target, rate, duration, think, max_think, keep_assets, keep_third_party } => {
            let opts = har::Options {
                target,
                rate,
                duration_secs: duration,
                think,
                max_think_secs: max_think,
                keep_assets,
                keep_third_party,
            };
            std::process::exit(import_har(&file, output.as_deref(), &opts))
        }
        Cmd::Compare { base, candidate, max_p99_pct, max_p50_pct, max_error_pts, max_throughput_drop_pct } => {
            let limits =
                stressr_engine::compare::Limits { max_p99_pct, max_p50_pct, max_error_pts, max_throughput_drop_pct };
            std::process::exit(compare_files(&base, &candidate, &limits))
        }
        Cmd::Serve { data_dir, listen, token, allow_target, max_concurrent, keep_runs } => {
            let mut opts = stressr_server::Options::new(data_dir, listen);
            opts.token = token;
            opts.allow_targets = allow_target;
            opts.max_concurrent = max_concurrent;
            opts.keep_runs = keep_runs;
            // Stop promptly on SIGTERM (docker stop, ECS) as well as Ctrl-C. A run in progress is lost.
            tokio::select! {
                r = stressr_server::serve(opts) => {
                    if let Err(e) = r {
                        eprintln!("error: {e}");
                        std::process::exit(2);
                    }
                }
                _ = shutdown_signal() => println!("shutting down"),
            }
        }
        Cmd::Healthcheck { port } => std::process::exit(healthcheck(port)),
        Cmd::Validate { file, environment } => std::process::exit(validate(&file, environment.as_deref())),
        Cmd::Merge { files, json, allow_incomplete } => std::process::exit(merge(&files, json, allow_incomplete)),
        Cmd::BenchServer { port, delay_ms } => {
            let listener = TcpListener::bind(("127.0.0.1", port)).await.expect("bind");
            println!("bench server on http://127.0.0.1:{port} (delay {delay_ms}ms)");
            loop {
                let (stream, _) = listener.accept().await.expect("accept");
                tokio::spawn(async move {
                    let svc = service_fn(move |req| async move {
                        if delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        }
                        Ok::<_, Infallible>(demo_response(req.method(), req.uri().path()))
                    });
                    let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), svc).await;
                });
            }
        }
    }
}

fn import_har(file: &std::path::Path, output: Option<&std::path::Path>, opts: &har::Options) -> i32 {
    let src = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", file.display());
            return 2;
        }
    };
    let imported = match har::convert(&src, opts) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("error: {}: {e}", file.display());
            return 2;
        }
    };
    for n in &imported.notes {
        eprintln!("note: {n}");
    }
    match output {
        Some(path) => {
            if let Err(e) = std::fs::write(path, &imported.yaml) {
                eprintln!("error: cannot write {}: {e}", path.display());
                return 2;
            }
            eprintln!(
                "wrote {} ({} requests). Next: stressr validate {}",
                path.display(),
                imported.requests,
                path.display()
            );
        }
        None => print!("{}", imported.yaml),
    }
    0
}

fn validate(file: &std::path::Path, environment: Option<&str>) -> i32 {
    use stressr_script::{PhaseKind, Step};

    let src = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", file.display());
            return 2;
        }
    };
    let parsed = match stressr_script::parse_with_environment(&src, environment) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}: invalid\n  {e}", file.display());
            return 1;
        }
    };
    let s = &parsed.script;

    if s.config.hooks.is_some() {
        let base = file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| std::path::Path::new("."));
        if let Err(e) = stressr_engine::scenario::check_hooks(s, base) {
            eprintln!("{}: invalid\n  {e}", file.display());
            return 1;
        }
    }

    println!("{}: valid", file.display());
    println!("target:   {}", s.config.target);
    println!("duration: {:.0}s   expected arrivals: {:.0}", s.total_duration().as_secs_f64(), s.expected_arrivals());
    println!("phases:");
    for (i, p) in s.config.phases.iter().enumerate() {
        let what = match &p.kind {
            PhaseKind::Constant { rate } => format!("{rate}/s"),
            PhaseKind::Ramp { from, to } => format!("{from}/s -> {to}/s"),
            PhaseKind::Count { count } => format!("{count} arrivals"),
            PhaseKind::Pause => "pause".to_string(),
        };
        let name = p.name.as_deref().unwrap_or("-");
        println!("  {}. {:<14} {:>6.0}s  {}", i + 1, name, p.duration.as_secs_f64(), what);
    }
    println!("scenarios:");
    let total_weight: u32 = s.scenarios.iter().map(|x| x.weight).sum();
    for (i, sc) in s.scenarios.iter().enumerate() {
        fn count(steps: &[Step]) -> usize {
            steps
                .iter()
                .map(|st| match st {
                    Step::Request(_) => 1,
                    Step::Think(_) | Step::Log(_) | Step::Call(_) => 0,
                    Step::Loop { steps, .. } => count(steps),
                })
                .sum()
        }
        println!(
            "  {}. {:<20} weight {} ({:.0}%)  {} request step(s)",
            i + 1,
            sc.name.as_deref().unwrap_or("-"),
            sc.weight,
            100.0 * sc.weight as f64 / total_weight as f64,
            count(&sc.flow)
        );
    }
    if !parsed.warnings.is_empty() {
        println!("warnings:");
        for w in &parsed.warnings {
            println!("  - {w}");
        }
    }
    0
}

/// Routes for trying scenario files locally (see examples/local.yml).
fn demo_response(method: &hyper::Method, path: &str) -> Response<Full<Bytes>> {
    let json = |status: u16, body: String| {
        Response::builder()
            .status(status)
            .header("content-type", "application/json")
            .header("x-demo", "stressr")
            .body(Full::new(Bytes::from(body)))
            .unwrap()
    };
    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    match (method.as_str(), seg.as_slice()) {
        ("GET", ["products"]) => json(200, r#"{"items":[{"id":42,"name":"widget"},{"id":43,"name":"gadget"}]}"#.into()),
        ("GET", ["products", id]) => json(200, format!(r#"{{"id":"{id}","ok":true}}"#)),
        ("POST", ["cart"]) => json(201, r#"{"cartId":"c-1"}"#.into()),
        ("GET", ["cart", id]) => json(200, format!(r#"{{"cart":"{id}"}}"#)),
        (_, ["status", code]) => json(code.parse().unwrap_or(200), "{}".into()),
        _ => Response::new(Full::new(Bytes::from_static(b"ok"))),
    }
}

async fn run_url(url: String, rate: f64, duration: u64, max_in_flight: usize) {
    let cfg = stressr_engine::Config { url, rate, duration: Duration::from_secs(duration), max_in_flight };
    match stressr_engine::run(cfg).await {
        Ok(rep) => {
            println!("{}", rep.summary);
            println!("wall: {:.2?}   delayed starts (in-flight cap hit): {}", rep.wall, rep.saturated_starts);
            if rep.saturated_starts > 0 {
                eprintln!("warning: generator or target saturated; raise --max-in-flight or lower --rate");
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    }
}

/// Exit codes: 0 all ensure checks passed, 1 an ensure check failed, 2 could not run.
/// Everything `stressr run <file>` needs, gathered from the command line.
struct RunArgs {
    file: String,
    max_in_flight: usize,
    target_override: Option<String>,
    seed: u64,
    json_out: Option<std::path::PathBuf>,
    shard: Option<String>,
    start_at: Option<String>,
    quiet: bool,
    environment: Option<String>,
}

async fn run_scenario(args: RunArgs) -> i32 {
    let RunArgs { file, max_in_flight, target_override, seed, json_out, shard, start_at, quiet, environment } = args;
    let file = file.as_str();
    let shard = match shard.as_deref().map(timeparse::parse_shard).transpose() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let start_at = match start_at.as_deref().map(timeparse::parse_start_at).transpose() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let path = std::path::Path::new(file);
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: cannot read {file}: {e}");
            return 2;
        }
    };
    let parsed = match stressr_script::parse_with_environment(&src, environment.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{file}: invalid\n  {e}");
            return 2;
        }
    };
    for w in &parsed.warnings {
        eprintln!("warning: {w}");
    }
    let script = parsed.script;
    let target = target_override.clone().unwrap_or_else(|| script.config.target.clone());
    println!(
        "running {} against {}  ({:.0}s, ~{:.0} arrivals)",
        file,
        target,
        script.total_duration().as_secs_f64(),
        script.expected_arrivals()
    );

    // Ctrl+C stops the run early and still prints the report for what ran.
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
    }
    let opts = stressr_engine::scenario::ScriptOptions {
        max_in_flight,
        seed,
        base_dir: path.parent().map(|p| p.to_path_buf()).unwrap_or_default(),
        target: target_override,
        shard,
        start_at,
        progress: (!quiet).then(progress_printer),
        cancel: Some(cancel),
    };
    if let Some(s) = shard {
        println!("shard {}/{}: running every {}th arrival of the schedule", s.index, s.count, s.count);
    }
    let result = match stressr_engine::scenario::run_script_result(&script, opts).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    clear_progress_line();
    let rep = result.report();
    print_report(&rep);
    if shard.is_some() {
        println!("note: this is one shard; the exit code covers this slice only. Run `stressr merge` on all shard results for the verdict.");
    }
    if let Some(out) = json_out {
        if let Err(e) = write_result(&out, &result, &rep) {
            eprintln!("error: cannot write {}: {e}", out.display());
            return 2;
        }
        println!("result written to {}", out.display());
    }
    if rep.passed() {
        0
    } else {
        1
    }
}

/// Exit codes: 0 all ensure checks passed on the merged data, 1 a check failed, 2 could not merge.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            },
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn healthcheck(port: u16) -> i32 {
    use std::io::{Read, Write};
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let timeout = Duration::from_secs(3);
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&addr, timeout) else { return 1 };
    let _ = s.set_read_timeout(Some(timeout));
    if s.write_all(b"GET /api/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").is_err() {
        return 1;
    }
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    if out.starts_with("HTTP/1.1 200") {
        0
    } else {
        1
    }
}

fn read_result(path: &std::path::Path) -> Result<stressr_engine::result::RunResult, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    stressr_engine::result::RunResult::from_json(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn compare_files(base: &std::path::Path, candidate: &std::path::Path, limits: &stressr_engine::compare::Limits) -> i32 {
    use stressr_engine::compare::Unit;

    let (b, c) = match (read_result(base), read_result(candidate)) {
        (Ok(b), Ok(c)) => (b, c),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let cmp = stressr_engine::compare::compare(&b.report(), &c.report(), limits);
    println!("{:<12} {:>14} {:>14} {:>12}", "", "baseline", "candidate", "change");
    for r in &cmp.rows {
        let show = |v: f64| match r.unit {
            Unit::Count => format!("{v:.0}"),
            Unit::PerSecond => format!("{v:.1}/s"),
            Unit::Percent => format!("{v:.2}%"),
            Unit::Millis => format!("{v:.1} ms"),
        };
        let change = match (r.change, r.unit) {
            (Some(c), Unit::Percent) => format!("{c:+.2} pts"),
            (Some(c), _) => format!("{c:+.1}%"),
            (None, _) if r.candidate > 0.0 => "new".to_string(),
            (None, _) => "-".to_string(),
        };
        let mark = if r.breached {
            "  <- over the limit"
        } else if r.worse {
            "  worse"
        } else if r.better {
            "  better"
        } else {
            ""
        };
        println!("{:<12} {:>14} {:>14} {:>12}{mark}", r.name, show(r.base), show(r.candidate), change);
    }
    if cmp.passed() {
        println!("\nwithin limits");
        0
    } else {
        println!();
        for b in &cmp.breaches {
            println!("FAIL: {b}");
        }
        1
    }
}

fn merge(files: &[std::path::PathBuf], json_out: Option<std::path::PathBuf>, allow_incomplete: bool) -> i32 {
    let mut merged: Option<stressr_engine::result::RunResult> = None;
    for f in files {
        let text = match std::fs::read_to_string(f) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("error: cannot read {}: {e}", f.display());
                return 2;
            }
        };
        let r = match stressr_engine::result::RunResult::from_json(&text) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("error: {}: {e}", f.display());
                return 2;
            }
        };
        match merged.as_mut() {
            None => merged = Some(r),
            Some(m) => {
                if let Err(e) = m.merge(&r) {
                    eprintln!("error: {}: {e}", f.display());
                    return 2;
                }
            }
        }
    }
    let merged = merged.expect("at least one file");
    let rep = merged.report();
    println!("merged {} result file(s)", files.len());
    print_report(&rep);
    if !rep.missing_shards.is_empty() {
        let list: Vec<String> = rep.missing_shards.iter().map(|i| i.to_string()).collect();
        eprintln!(
            "{}: shard(s) {} of {} missing, so these totals are incomplete",
            if allow_incomplete { "warning" } else { "error" },
            list.join(", "),
            rep.shards.first().map_or(0, |s| s.count)
        );
        if !allow_incomplete {
            eprintln!("pass --allow-incomplete to get a verdict anyway");
            return 2;
        }
    }
    if let Some(out) = json_out {
        if let Err(e) = write_result(&out, &merged, &rep) {
            eprintln!("error: cannot write {}: {e}", out.display());
            return 2;
        }
        println!("merged result written to {}", out.display());
    }
    if rep.passed() {
        0
    } else {
        1
    }
}

/// The result file is the mergeable result plus a human-readable `summary`
/// (ignored when the file is read back).
fn write_result(
    out: &std::path::Path,
    result: &stressr_engine::result::RunResult,
    rep: &stressr_engine::scenario::ScriptReport,
) -> std::io::Result<()> {
    let mut v: serde_json::Value = serde_json::from_str(&result.to_json()).expect("valid json");
    v["summary"] = report_summary_json(rep);
    std::fs::write(out, serde_json::to_string_pretty(&v).expect("serializable"))
}

fn print_report(r: &stressr_engine::scenario::ScriptReport) {
    let ms = |us: u64| format!("{:.2}ms", us as f64 / 1000.0);
    println!();
    if !r.shards.is_empty() {
        let list: Vec<String> = r.shards.iter().map(|s| format!("{}/{}", s.index, s.count)).collect();
        println!("shards: {}", list.join(" "));
    }
    println!(
        "virtual users: {} started, {} completed, {} aborted   (planned {})",
        r.vus_started, r.vus_completed, r.vus_aborted, r.planned_arrivals
    );
    println!(
        "requests: {}   failed: {} ({:.2}%)   expect failures: {}   capture failures: {}   achieved rps: {:.1}",
        r.requests, r.failed_requests, r.error_rate_pct, r.expect_failures, r.capture_failures, r.overall.rps
    );
    if r.missing_vars > 0 {
        println!("warning: {} variable reference(s) had no value at run time and rendered empty", r.missing_vars);
    }
    if !r.error_causes.is_empty() {
        println!("why requests failed (no response):");
        for (cause, n) in &r.error_causes {
            println!("  {n:>8}  {cause}");
        }
    }
    if r.stopped_early {
        println!("note: the run was stopped early, so these numbers cover only part of the plan");
    }
    if r.hook_errors > 0 {
        println!("warning: {} hook call(s) failed (see messages above); those users stopped early", r.hook_errors);
    }
    if !r.counters.is_empty() {
        println!("counters (from hooks):");
        for (k, v) in &r.counters {
            println!("  {k:<28} {v}");
        }
    }
    print!("status: ");
    for (k, v) in &r.overall.status {
        print!(" {k}={v}");
    }
    println!();
    let row = |name: &str, s: &stressr_metrics::Summary| {
        println!(
            "  {:<34} n={:<7} p50 {:>9}  p90 {:>9}  p99 {:>9}  max {:>9}",
            if name.len() > 34 { &name[..34] } else { name },
            s.requests,
            ms(s.corrected.p50_us),
            ms(s.corrected.p90_us),
            ms(s.corrected.p99_us),
            ms(s.corrected.max_us)
        );
    };
    println!("latency (corrected = from intended start):");
    row("ALL", &r.overall);
    for (name, s) in &r.by_label {
        row(name, s);
    }
    println!("service-time p99 (from actual send): {}", ms(r.overall.service.p99_us));
    if !r.checks.is_empty() {
        println!("ensure:");
        for c in &r.checks {
            println!(
                "  {} {:<28} actual {:>9.2}  limit {:>9.2}",
                if c.passed { "PASS" } else { "FAIL" },
                c.name,
                c.actual,
                c.limit
            );
        }
    }
}

fn report_summary_json(r: &stressr_engine::scenario::ScriptReport) -> serde_json::Value {
    use serde_json::json;
    let stats = |s: &stressr_metrics::Summary| {
        json!({
            "requests": s.requests,
            "errors": s.errors,
            "rps": s.rps,
            "status": s.status.iter().map(|(k, v)| (k.to_string(), *v)).collect::<std::collections::BTreeMap<_, _>>(),
            "corrected_us": {"p50": s.corrected.p50_us, "p90": s.corrected.p90_us, "p99": s.corrected.p99_us,
                              "p999": s.corrected.p999_us, "max": s.corrected.max_us},
            "service_us": {"p50": s.service.p50_us, "p90": s.service.p90_us, "p99": s.service.p99_us,
                            "p999": s.service.p999_us, "max": s.service.max_us},
        })
    };
    let v = json!({
        "wall_seconds": r.wall.as_secs_f64(),
        "planned_arrivals": r.planned_arrivals,
        "vus": {"started": r.vus_started, "completed": r.vus_completed, "aborted": r.vus_aborted},
        "requests": r.requests,
        "failed_requests": r.failed_requests,
        "expect_failures": r.expect_failures,
        "capture_failures": r.capture_failures,
        "missing_vars": r.missing_vars,
        "hook_errors": r.hook_errors,
        "counters": r.counters.iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
        "error_rate_pct": r.error_rate_pct,
        "overall": stats(&r.overall),
        "by_label": r.by_label.iter().map(|(k, s)| (k.clone(), stats(s))).collect::<std::collections::BTreeMap<_, _>>(),
        "ensure": r.checks.iter().map(|c| json!({"name": c.name, "limit": c.limit, "actual": c.actual, "passed": c.passed})).collect::<Vec<_>>(),
        "passed": r.passed(),
    });
    v
}

/// Live status line on stderr: rewritten in place on a terminal, one plain line
/// every 5 seconds otherwise (CI logs). stdout stays clean for the report.
fn progress_printer() -> stressr_engine::scenario::ProgressFn {
    use std::io::{IsTerminal, Write};
    let tty = std::io::stderr().is_terminal();
    let ticks = std::sync::atomic::AtomicU64::new(0);
    std::sync::Arc::new(move |p: &stressr_engine::scenario::Progress| {
        let n = ticks.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let pct_failed = if p.requests == 0 { 0.0 } else { 100.0 * p.failed as f64 / p.requests as f64 };
        let line = format!(
            "[{:>4.0}s/{:>4.0}s] arrivals {}/{}  {:.0} req/s  in-flight {}  failed {} ({:.1}%)  p99 {}",
            p.elapsed.as_secs_f64(),
            p.planned.as_secs_f64(),
            p.arrivals_started,
            p.arrivals_planned,
            p.rps,
            p.in_flight,
            p.failed,
            pct_failed,
            p.p99_ms.map_or("-".to_string(), |v| format!("~{v:.1}ms")),
        );
        let mut err = std::io::stderr().lock();
        if tty {
            let _ = write!(err, "\r{line}\x1b[K");
            let _ = err.flush();
        } else if n.is_multiple_of(5) {
            let _ = writeln!(err, "{line}");
        }
    })
}

fn clear_progress_line() {
    use std::io::{IsTerminal, Write};
    if std::io::stderr().is_terminal() {
        let mut err = std::io::stderr().lock();
        let _ = write!(err, "\r\x1b[K");
        let _ = err.flush();
    }
}
