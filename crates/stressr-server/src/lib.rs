//! stressr as a shared service. See https://stressr.dev/server-api/.

mod api;
mod jsonout;
mod runs;
mod store;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

pub use store::{Meta, Store};

#[derive(Debug, Clone)]
pub struct Options {
    pub data_dir: PathBuf,
    pub listen: SocketAddr,
    /// Shared secret. Required unless listening on a loopback address.
    pub token: Option<String>,
    /// When non-empty, runs may only hit these hosts (`*.example.com` allowed).
    pub allow_targets: Vec<String>,
    pub max_concurrent: usize,
    /// Finished runs kept; the oldest are removed beyond this.
    pub keep_runs: usize,
}

impl Options {
    pub fn new(data_dir: PathBuf, listen: SocketAddr) -> Options {
        Options { data_dir, listen, token: None, allow_targets: Vec::new(), max_concurrent: 1, keep_runs: 500 }
    }
}

/// A run in progress.
pub(crate) struct Active {
    pub meta: Meta,
    pub cancel: Arc<AtomicBool>,
    pub live: Arc<Mutex<runs::Live>>,
}

pub struct App {
    pub(crate) opts: Options,
    pub(crate) store: Store,
    pub(crate) active: Mutex<HashMap<String, Active>>,
    /// Serialises read-modify-write of baselines.json and schedules.json.
    pub(crate) files: Mutex<()>,
}

/// Opens the data folder and binds the address, but does not serve yet.
pub async fn bind(opts: Options) -> Result<(TcpListener, Arc<App>), String> {
    if opts.token.as_deref() == Some("") {
        return Err("the token is empty".into());
    }
    if !opts.listen.ip().is_loopback() && opts.token.is_none() {
        return Err(format!(
            "refusing to listen on {} without a token: anyone who can reach it could start load tests. \
             Set --token (or STRESSR_TOKEN), or listen on 127.0.0.1.",
            opts.listen
        ));
    }
    if opts.max_concurrent == 0 {
        return Err("max-concurrent must be at least 1".into());
    }
    let store = Store::open(&opts.data_dir)?;
    let listener =
        TcpListener::bind(opts.listen).await.map_err(|e| format!("cannot listen on {}: {e}", opts.listen))?;
    let app = Arc::new(App { opts, store, active: Mutex::new(HashMap::new()), files: Mutex::new(()) });
    Ok((listener, app))
}

/// Serves until the process ends. Also runs the scheduler.
pub async fn serve_on(listener: TcpListener, app: Arc<App>) {
    runs::spawn_scheduler(app.clone());
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        let app = app.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req| api::handle(app.clone(), req));
            let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), svc).await;
        });
    }
}

pub async fn serve(opts: Options) -> Result<(), String> {
    let (listener, app) = bind(opts).await?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    println!("stressr server on http://{addr}");
    println!("data folder: {}", app.opts.data_dir.display());
    if app.opts.token.is_some() {
        println!("token required for the API");
    } else {
        println!("no token (loopback only)");
    }
    if !app.opts.allow_targets.is_empty() {
        println!("runs limited to: {}", app.opts.allow_targets.join(", "));
    }
    serve_on(listener, app).await;
    Ok(())
}
