//! Open-model load engine.
//!
//! Requests are scheduled at a fixed arrival rate regardless of how fast the
//! target responds. Each request is stamped with its *intended* start time, so
//! latency includes any time spent queued behind a slow target or a saturated
//! generator (no coordinated omission).

pub mod compare;
mod cookies;
pub mod js;
pub mod result;
mod schedule;
mod timer;

pub mod scenario;

use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::{Request, Uri};
use hyper_util::{
    client::legacy::{connect::HttpConnector, Client},
    rt::TokioExecutor,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stressr_metrics::{Recorder, Summary};
use tokio::sync::Semaphore;
use tokio::time::{sleep_until, Instant};

/// Spin-yield for the final stretch before a deadline. Timers tick at ~1 ms, so
/// a plain `sleep_until` is up to a millisecond late, and that lateness would be
/// charged to request latency. Sleep until shortly before, then yield in a loop.
const SPIN_WINDOW: Duration = Duration::from_millis(2);

/// Target requests/second handled by one scheduler task before adding another.
const RATE_PER_SCHEDULER: f64 = 15_000.0;

async fn wait_until(deadline: Instant) {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return; // behind schedule: fire immediately, intended time is kept
        }
        let remaining = deadline - now;
        if remaining > SPIN_WINDOW {
            sleep_until(deadline - SPIN_WINDOW).await;
        } else {
            tokio::task::yield_now().await;
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid url: {0}")]
    Url(#[from] hyper::http::uri::InvalidUri),
    #[error("rate must be > 0")]
    BadRate,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub url: String,
    /// Requests per second.
    pub rate: f64,
    pub duration: Duration,
    /// Upper bound on concurrent in-flight requests (protects the generator).
    pub max_in_flight: usize,
}

pub struct RunReport {
    pub summary: Summary,
    pub wall: Duration,
    /// Requests that had to wait for a free in-flight slot.
    pub saturated_starts: u64,
}

type HttpClient = Client<HttpConnector, Empty<Bytes>>;

/// Recorder shards: tasks pick a shard by sequence number, so completions on
/// different threads rarely contend on one lock. Merged once at the end.
struct Shards(Vec<Mutex<Recorder>>);

impl Shards {
    fn new(n: usize) -> Self {
        Self((0..n).map(|_| Mutex::new(Recorder::new())).collect())
    }
    fn get(&self, seq: u64) -> &Mutex<Recorder> {
        &self.0[(seq as usize) % self.0.len()]
    }
    fn merged(&self) -> Recorder {
        let mut all = Recorder::new();
        for s in &self.0 {
            all.merge(&s.lock().unwrap());
        }
        all
    }
}

pub async fn run(cfg: Config) -> Result<RunReport, Error> {
    if cfg.rate <= 0.0 {
        return Err(Error::BadRate);
    }
    let uri: Uri = cfg.url.parse()?;
    let _timer = timer::HighResTimer::acquire();

    let client: HttpClient =
        Client::builder(TokioExecutor::new()).pool_max_idle_per_host(cfg.max_in_flight).build_http();

    let shard_count = std::thread::available_parallelism().map_or(8, |n| n.get()).max(2) * 2;
    let shards = Arc::new(Shards::new(shard_count));
    let permits = Arc::new(Semaphore::new(cfg.max_in_flight));
    let saturated = Arc::new(AtomicU64::new(0));
    let pending = Arc::new(AtomicU64::new(0));

    let period = Duration::from_secs_f64(1.0 / cfg.rate);
    let total = (cfg.rate * cfg.duration.as_secs_f64()).round() as u64;
    let start = Instant::now();

    // One scheduler can only spawn so many tasks per second, so high rates are
    // split across several. Scheduler `i` owns requests i, i+N, i+2N, ... which
    // keeps the global arrival times evenly spaced. Low rates use a single
    // scheduler so the final-stretch spin-yield doesn't burn extra cores.
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    let schedulers = ((cfg.rate / RATE_PER_SCHEDULER).ceil() as usize).clamp(1, workers.max(1));

    let mut scheduler_handles = Vec::with_capacity(schedulers);
    for i in 0..schedulers {
        let (client, uri, shards) = (client.clone(), uri.clone(), shards.clone());
        let (permits, saturated, pending) = (permits.clone(), saturated.clone(), pending.clone());
        scheduler_handles.push(tokio::spawn(async move {
            let mut n = i as u64;
            while n < total {
                let intended = start + period.mul_f64(n as f64);
                wait_until(intended).await;

                pending.fetch_add(1, Ordering::Relaxed);
                let (client, uri, shards, pending) = (client.clone(), uri.clone(), shards.clone(), pending.clone());
                match permits.clone().try_acquire_owned() {
                    Ok(permit) => {
                        tokio::spawn(async move {
                            let _permit = permit;
                            fire(client, uri, shards, n, intended).await;
                            pending.fetch_sub(1, Ordering::Release);
                        });
                    }
                    Err(_) => {
                        // Cap reached: wait for a slot inside the task so the
                        // scheduler keeps its cadence. The wait is charged to
                        // corrected latency.
                        saturated.fetch_add(1, Ordering::Relaxed);
                        let permits = permits.clone();
                        tokio::spawn(async move {
                            let _permit = permits.acquire_owned().await.expect("semaphore open");
                            fire(client, uri, shards, n, intended).await;
                            pending.fetch_sub(1, Ordering::Release);
                        });
                    }
                }
                n += schedulers as u64;
            }
        }));
    }
    for h in scheduler_handles {
        let _ = h.await;
    }
    // All requests are spawned; wait for the stragglers to finish.
    while pending.load(Ordering::Acquire) > 0 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let wall = start.elapsed();

    let summary = shards.merged().summary(wall);
    Ok(RunReport { summary, wall, saturated_starts: saturated.load(Ordering::Relaxed) })
}

async fn fire(client: HttpClient, uri: Uri, shards: Arc<Shards>, seq: u64, intended: Instant) {
    let sent = Instant::now();
    let req = Request::builder().uri(uri).body(Empty::<Bytes>::new()).expect("valid request");

    let result = async {
        let resp = client.request(req).await.map_err(|_| ())?;
        let status = resp.status().as_u16();
        resp.into_body().collect().await.map_err(|_| ())?;
        Ok::<u16, ()>(status)
    }
    .await;

    let done = Instant::now();
    let (corrected, service) = (done - intended, done - sent);
    let mut r = shards.get(seq).lock().unwrap();
    match result {
        Ok(status) => r.record_response(status, corrected, service),
        Err(()) => r.record_error(corrected),
    }
}
