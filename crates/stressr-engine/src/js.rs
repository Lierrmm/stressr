//! JavaScript hooks, run on QuickJS.
//!
//! A hooks file is an ES module whose exported functions the scenario calls by name. Each worker
//! thread owns one runtime with the module loaded; virtual users send it a job (function name,
//! optional argument, their variables) and get the changed variables back. Hooks may be plain
//! functions or `async` ones, but there are no timers, network or `require`: a hook that waits
//! on something that never settles is reported as an error, and one that runs longer than
//! `HOOK_TIMEOUT` is interrupted.

use base64::Engine as _;
use hmac::{Hmac, Mac};
use rquickjs::{Context, Ctx, Function, Module, Promise, Runtime};
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// A single hook call may run this long before it is interrupted.
pub const HOOK_TIMEOUT: Duration = Duration::from_secs(5);
const MEMORY_LIMIT: usize = 256 * 1024 * 1024;

const PRELUDE: &str = r#"
const __fmt = (x) => { if (typeof x === 'string') return x; try { return JSON.stringify(x); } catch (e) { return String(x); } };
const __log = (...a) => __print(a.map(__fmt).join(' '));
globalThis.console = { log: __log, info: __log, warn: __log, error: __log, debug: __log };
globalThis.env = Object.freeze(JSON.parse(__env));
globalThis.stressr = { sha256Hex: __sha256, hmacSha256Hex: __hmac, base64Encode: __b64e, base64Decode: __b64d, uuid: __uuid };
globalThis.__invoke = function (name, argJson, varsJson) {
  return new Promise((resolve) => resolve((function () {
    const fn = __hooks[name];
    if (typeof fn !== 'function') throw new Error('the hooks file has no exported function `' + name + '`');
    const fails = [], counts = [];
    const ctx = {
      vars: JSON.parse(varsJson),
      fail(m) { fails.push(String(m)); },
      count(n, v) { counts.push([String(n), v === undefined ? 1 : Number(v)]); },
    };
    const hasArg = argJson != null;
    const arg = hasArg ? JSON.parse(argJson) : undefined;
    const r = hasArg ? fn(arg, ctx) : fn(ctx);
    return Promise.resolve(r).then((rv) => JSON.stringify({
      vars: ctx.vars,
      arg: (rv && typeof rv === 'object') ? rv : arg,
      fails, counts,
    }));
  })())).catch((e) => JSON.stringify({ error: (e && e.message !== undefined ? e.name + ': ' + e.message : String(e)) + (e && e.stack ? '\n' + e.stack : '') }));
};
"#;

/// What a hook call changed.
#[derive(Debug, Default)]
pub struct Outcome {
    /// The virtual user's variables after the call (`ctx.vars`).
    pub vars: HashMap<String, String>,
    /// The argument as the hook left it (mutated in place, or the object it returned).
    pub arg: Option<Json>,
    /// Messages passed to `ctx.fail(...)`.
    pub failures: Vec<String>,
    /// `ctx.count(name, n)` calls.
    pub counts: Vec<(String, f64)>,
}

struct Job {
    func: String,
    arg: Option<String>,
    vars: String,
    reply: oneshot::Sender<Result<Outcome, String>>,
}

#[derive(Debug)]
pub struct JsPool {
    senders: Vec<mpsc::Sender<Job>>,
    next: AtomicUsize,
}

impl JsPool {
    /// Loads `source` on `threads` workers and checks that every name in `needed` is an exported function.
    pub fn start(source: &str, file_name: &str, needed: &[String], threads: usize) -> Result<JsPool, String> {
        let threads = threads.max(1);
        let mut senders = Vec::new();
        let mut ready = Vec::new();
        for i in 0..threads {
            let (tx, rx) = mpsc::channel::<Job>();
            let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
            let (source, file_name, needed) = (source.to_string(), file_name.to_string(), needed.to_vec());
            std::thread::Builder::new()
                .name(format!("stressr-js-{i}"))
                .spawn(move || worker(&source, &file_name, &needed, rx, ready_tx))
                .map_err(|e| format!("cannot start a JavaScript worker: {e}"))?;
            senders.push(tx);
            ready.push(ready_rx);
        }
        for r in ready {
            r.recv().map_err(|_| "a JavaScript worker stopped while starting".to_string())??;
        }
        Ok(JsPool { senders, next: AtomicUsize::new(0) })
    }

    /// Calls `func`. With an argument the hook is `fn(arg, ctx)`, without it `fn(ctx)`.
    pub async fn call(
        &self,
        func: &str,
        arg: Option<&Json>,
        vars: &HashMap<String, String>,
    ) -> Result<Outcome, String> {
        let (reply, rx) = oneshot::channel();
        let job = Job {
            func: func.to_string(),
            arg: arg.map(Json::to_string),
            vars: serde_json::to_string(vars).map_err(|e| e.to_string())?,
            reply,
        };
        let i = self.next.fetch_add(1, Ordering::Relaxed) % self.senders.len();
        self.senders[i].send(job).map_err(|_| "the JavaScript worker has stopped".to_string())?;
        rx.await.map_err(|_| "the JavaScript worker has stopped".to_string())?
    }
}

fn worker(
    source: &str,
    file_name: &str,
    needed: &[String],
    jobs: mpsc::Receiver<Job>,
    ready: mpsc::Sender<Result<(), String>>,
) {
    let started = Instant::now();
    let deadline_ms = Arc::new(AtomicU64::new(0));
    let rt = match Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            let _ = ready.send(Err(format!("cannot create a JavaScript runtime: {e}")));
            return;
        }
    };
    rt.set_memory_limit(MEMORY_LIMIT);
    let d = deadline_ms.clone();
    rt.set_interrupt_handler(Some(Box::new(move || {
        let limit = d.load(Ordering::Relaxed);
        limit != 0 && started.elapsed().as_millis() as u64 > limit
    })));
    let ctx = match Context::full(&rt) {
        Ok(c) => c,
        Err(e) => {
            let _ = ready.send(Err(format!("cannot create a JavaScript context: {e}")));
            return;
        }
    };

    let loaded = ctx.with(|ctx| load(&ctx, source, file_name, needed));
    let failed = loaded.is_err();
    let _ = ready.send(loaded);
    if failed {
        return;
    }

    while let Ok(job) = jobs.recv() {
        deadline_ms.store(started.elapsed().as_millis() as u64 + HOOK_TIMEOUT.as_millis() as u64, Ordering::Relaxed);
        let result = ctx.with(|ctx| run_job(&ctx, &job));
        deadline_ms.store(0, Ordering::Relaxed);
        let _ = job.reply.send(result);
    }
}

fn describe(ctx: &Ctx<'_>, e: rquickjs::Error) -> String {
    if matches!(e, rquickjs::Error::Exception) {
        let v = ctx.catch();
        if let Some(ex) = v.as_exception() {
            let msg = ex.message().unwrap_or_default();
            let stack = ex.stack().unwrap_or_default();
            return if stack.is_empty() { msg } else { format!("{msg}\n{stack}") };
        }
        return format!("{v:?}");
    }
    e.to_string()
}

fn load<'js>(ctx: &Ctx<'js>, source: &str, file_name: &str, needed: &[String]) -> Result<(), String> {
    let g = ctx.globals();
    let env: HashMap<String, String> = std::env::vars().collect();
    let set = |name: &str, f: Function<'js>| g.set(name, f).map_err(|e| e.to_string());

    g.set("__env", serde_json::to_string(&env).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    set("__print", Function::new(ctx.clone(), |s: String| eprintln!("{s}")).map_err(|e| e.to_string())?)?;
    set(
        "__sha256",
        Function::new(ctx.clone(), |s: String| hex(&Sha256::digest(s.as_bytes()))).map_err(|e| e.to_string())?,
    )?;
    set(
        "__hmac",
        Function::new(ctx.clone(), |key: String, msg: String| {
            let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("hmac takes any key length");
            mac.update(msg.as_bytes());
            hex(&mac.finalize().into_bytes())
        })
        .map_err(|e| e.to_string())?,
    )?;
    set(
        "__b64e",
        Function::new(ctx.clone(), |s: String| base64::engine::general_purpose::STANDARD.encode(s.as_bytes()))
            .map_err(|e| e.to_string())?,
    )?;
    set(
        "__b64d",
        Function::new(ctx.clone(), |s: String| -> String {
            base64::engine::general_purpose::STANDARD
                .decode(s.trim())
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        })
        .map_err(|e| e.to_string())?,
    )?;
    set("__uuid", Function::new(ctx.clone(), || -> String { uuid_v4() }).map_err(|e| e.to_string())?)?;

    ctx.eval::<(), _>(PRELUDE).map_err(|e| format!("internal error in the hooks prelude: {}", describe(ctx, e)))?;

    let module =
        Module::declare(ctx.clone(), file_name, source).map_err(|e| format!("{file_name}: {}", describe(ctx, e)))?;
    let (module, promise) = module.eval().map_err(|e| format!("{file_name}: {}", describe(ctx, e)))?;
    promise.finish::<()>().map_err(|e| format!("{file_name}: {}", describe(ctx, e)))?;
    let ns = module.namespace().map_err(|e| format!("{file_name}: {}", describe(ctx, e)))?;
    g.set("__hooks", ns).map_err(|e| e.to_string())?;

    for name in needed {
        let kind: String = ctx
            .eval(format!("typeof __hooks[{}]", serde_json::to_string(name).expect("string")))
            .map_err(|e| describe(ctx, e))?;
        if kind != "function" {
            return Err(format!(
                "{file_name} has no exported function `{name}` (export it with `export function {name}(...)`)"
            ));
        }
    }
    Ok(())
}

fn run_job(ctx: &Ctx<'_>, job: &Job) -> Result<Outcome, String> {
    let invoke: Function<'_> = ctx.globals().get("__invoke").map_err(|e| e.to_string())?;
    let promise: Promise<'_> = invoke
        .call((job.func.as_str(), job.arg.as_deref(), job.vars.as_str()))
        .map_err(|e| format!("{}: {}", job.func, describe(ctx, e)))?;
    let text: String = promise.finish().map_err(|e| match e {
        rquickjs::Error::WouldBlock => format!(
            "{}: the hook never finished (timers, network and other event-loop work are not available in hooks)",
            job.func
        ),
        rquickjs::Error::Exception => {
            let d = describe(ctx, e);
            if d.contains("interrupted") {
                format!("{}: stopped after running longer than {}s", job.func, HOOK_TIMEOUT.as_secs())
            } else {
                format!("{}: {d}", job.func)
            }
        }
        other => format!("{}: {other}", job.func),
    })?;

    let v: Json = serde_json::from_str(&text).map_err(|e| format!("{}: bad hook result: {e}", job.func))?;
    if let Some(err) = v.get("error").and_then(Json::as_str) {
        let msg = if err.contains("interrupted") {
            format!("stopped after running longer than {}s", HOOK_TIMEOUT.as_secs())
        } else {
            err.to_string()
        };
        return Err(format!("{}: {msg}", job.func));
    }
    let mut out = Outcome::default();
    if let Some(vars) = v.get("vars").and_then(Json::as_object) {
        for (k, val) in vars {
            if let Some(s) = coerce_var(val) {
                out.vars.insert(k.clone(), s);
            }
        }
    }
    out.arg = v.get("arg").cloned().filter(|a| !a.is_null());
    if let Some(f) = v.get("fails").and_then(Json::as_array) {
        out.failures = f.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
    }
    if let Some(c) = v.get("counts").and_then(Json::as_array) {
        for item in c {
            if let (Some(n), Some(x)) = (item.get(0).and_then(Json::as_str), item.get(1).and_then(Json::as_f64)) {
                if x.is_finite() {
                    out.counts.push((n.to_string(), x));
                }
            }
        }
    }
    Ok(out)
}

/// Variables are strings; other JSON scalars are written out, objects and arrays as JSON text,
/// and `null` removes the variable.
fn coerce_var(v: &Json) -> Option<String> {
    match v {
        Json::Null => None,
        Json::String(s) => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        Json::Bool(b) => Some(b.to_string()),
        other => Some(other.to_string()),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn uuid_v4() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut b = [0u8; 16];
    for chunk in b.chunks_mut(8) {
        let r = RandomState::new().build_hasher().finish().to_le_bytes();
        chunk.copy_from_slice(&r[..chunk.len()]);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex(&b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SRC: &str = r#"
        export function setCounter(ctx) { ctx.vars.n = Number(ctx.vars.n || 0) + 1; ctx.vars.gone = null; ctx.count('hits'); ctx.count('bytes', 5); }
        export function sign(req, ctx) { req.headers['x-sig'] = stressr.hmacSha256Hex('k', req.url); }
        export function replace(req) { return { ...req, method: 'PUT' }; }
        export async function slow(ctx) { await Promise.resolve(); ctx.vars.done = 'yes'; }
        export function boom() { throw new Error('nope'); }
        export function spin() { for (;;) {} }
        export async function forever() { await new Promise(() => {}); }
        export function failer(res, ctx) { if (res.status >= 400) ctx.fail('bad status ' + res.status); console.log('seen', res.status); }
        export function utils(ctx) {
            ctx.vars.sha = stressr.sha256Hex('abc'); ctx.vars.b64 = stressr.base64Encode('hi'); ctx.vars.un = stressr.base64Decode('aGk=');
            ctx.vars.id = stressr.uuid(); ctx.vars.hasEnv = typeof env === 'object'; ctx.vars.obj = { a: 1 };
        }
    "#;

    fn pool() -> JsPool {
        let names: Vec<String> =
            ["setCounter", "sign", "replace", "slow", "boom", "spin", "forever", "failer", "utils"]
                .map(String::from)
                .to_vec();
        JsPool::start(SRC, "hooks.js", &names, 2).unwrap()
    }

    fn vars(p: &[(&str, &str)]) -> HashMap<String, String> {
        p.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[tokio::test]
    async fn hooks_change_variables_and_report_counts() {
        let p = pool();
        let o = p.call("setCounter", None, &vars(&[("n", "4"), ("gone", "x"), ("keep", "k")])).await.unwrap();
        assert_eq!(o.vars.get("n").map(String::as_str), Some("5"));
        assert_eq!(o.vars.get("keep").map(String::as_str), Some("k"));
        assert!(!o.vars.contains_key("gone"), "null removes a variable");
        assert_eq!(o.counts, vec![("hits".to_string(), 1.0), ("bytes".to_string(), 5.0)]);
    }

    #[tokio::test]
    async fn arguments_can_be_mutated_or_replaced() {
        let p = pool();
        let req = json!({"url": "http://h/x", "method": "GET", "headers": {}});
        let o = p.call("sign", Some(&req), &HashMap::new()).await.unwrap();
        let sig = o.arg.unwrap()["headers"]["x-sig"].as_str().unwrap().to_string();
        assert_eq!(sig.len(), 64);
        let o = p.call("replace", Some(&req), &HashMap::new()).await.unwrap();
        assert_eq!(o.arg.unwrap()["method"], "PUT");
    }

    #[tokio::test]
    async fn async_hooks_helpers_and_failures_work() {
        let p = pool();
        assert_eq!(p.call("slow", None, &HashMap::new()).await.unwrap().vars["done"], "yes");
        let o = p.call("utils", None, &HashMap::new()).await.unwrap();
        assert_eq!(o.vars["sha"], "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(o.vars["b64"], "aGk=");
        assert_eq!(o.vars["un"], "hi");
        assert_eq!(o.vars["id"].len(), 36);
        assert_eq!(o.vars["hasEnv"], "true");
        assert_eq!(o.vars["obj"], "{\"a\":1}");
        let o = p.call("failer", Some(&json!({"status": 503})), &HashMap::new()).await.unwrap();
        assert_eq!(o.failures, vec!["bad status 503".to_string()]);
    }

    #[tokio::test]
    async fn errors_loops_and_hung_promises_are_reported_not_fatal() {
        let p = pool();
        let e = p.call("boom", None, &HashMap::new()).await.unwrap_err();
        assert!(e.contains("boom") && e.contains("nope"), "{e}");
        let e = p.call("forever", None, &HashMap::new()).await.unwrap_err();
        assert!(e.contains("never finished"), "{e}");
        let t = Instant::now();
        let e = p.call("spin", None, &HashMap::new()).await.unwrap_err();
        assert!(e.contains("longer than"), "{e}");
        assert!(t.elapsed() < Duration::from_secs(15));
        // the worker survives all of that
        assert!(p.call("setCounter", None, &HashMap::new()).await.is_ok());
    }

    #[test]
    fn startup_checks() {
        let e = JsPool::start(SRC, "hooks.js", &["missing".to_string()], 1).unwrap_err();
        assert!(e.contains("no exported function `missing`"), "{e}");
        let e = JsPool::start("export function (", "bad.js", &[], 1).unwrap_err();
        assert!(e.contains("bad.js"), "{e}");
        let e = JsPool::start("import x from './other.js';", "imp.js", &[], 1).unwrap_err();
        assert!(e.contains("imp.js"), "{e}");
    }
}
