//! `stressr import-har`: turn a browser recording (HAR) into a scenario file.
//!
//! The aim is a good starting point, not a perfect replay: static assets, third-party
//! calls, preflights and redirect targets are dropped, noisy headers are removed, and
//! anything that cannot be represented is skipped with a note rather than guessed.

use serde_json::Value as Json;
use serde_norway::{Mapping, Value as Yaml};
use std::collections::BTreeMap;
use url::Url;

pub struct Options {
    /// Base URL for the scenario; default is the most common origin in the recording.
    pub target: Option<String>,
    pub rate: f64,
    pub duration_secs: u64,
    /// Turn pauses between requests in the recording into `think` steps.
    pub think: bool,
    pub max_think_secs: u64,
    pub keep_assets: bool,
    pub keep_third_party: bool,
}

#[derive(Debug)]
pub struct Imported {
    pub yaml: String,
    pub requests: usize,
    pub notes: Vec<String>,
}

struct Entry {
    started: Option<f64>,
    duration_s: f64,
    method: String,
    url: Url,
    headers: Vec<(String, String)>,
    post: Option<Json>,
    status: u16,
    location: Option<String>,
    resource_type: String,
    response_mime: String,
}

const ASSET_TYPES: &[&str] = &["stylesheet", "image", "media", "font", "script", "texttrack", "manifest"];
const ASSET_MIME_PREFIXES: &[&str] = &["image/", "font/", "audio/", "video/", "text/css", "application/font"];
const ASSET_EXTENSIONS: &[&str] = &[
    "js", "mjs", "css", "map", "png", "jpg", "jpeg", "gif", "webp", "avif", "svg", "ico", "woff", "woff2", "ttf",
    "otf", "eot", "mp4", "webm", "mp3",
];
const DROPPED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "cookie",
    "accept-encoding",
    "connection",
    "keep-alive",
    "te",
    "transfer-encoding",
    "upgrade-insecure-requests",
    "pragma",
    "cache-control",
    "if-none-match",
    "if-modified-since",
    "if-match",
    "if-unmodified-since",
    "if-range",
    "range",
    "dnt",
    "priority",
];

pub fn convert(har: &str, o: &Options) -> Result<Imported, String> {
    let root: Json =
        serde_json::from_str(har.trim_start_matches('\u{feff}')).map_err(|e| format!("not valid JSON: {e}"))?;
    let raw = root
        .pointer("/log/entries")
        .and_then(Json::as_array)
        .ok_or("this does not look like a HAR file (no log.entries)")?;
    if raw.is_empty() {
        return Err("the HAR file has no entries".into());
    }

    let mut notes = Vec::new();
    let mut entries: Vec<Entry> = raw.iter().filter_map(parse_entry).collect();
    if entries.len() != raw.len() {
        notes.push(format!(
            "{} entries were skipped because they are not plain http(s) requests",
            raw.len() - entries.len()
        ));
    }
    if entries.iter().all(|e| e.started.is_some()) {
        entries.sort_by(|a, b| a.started.partial_cmp(&b.started).unwrap_or(std::cmp::Ordering::Equal));
    }

    // Browsers record both the 3xx and the request it led to. stressr follows redirects itself,
    // so keep the 3xx and drop the follow-up, or the page would be requested twice.
    let mut redirect_target = vec![false; entries.len()];
    for i in 0..entries.len() {
        let Some(loc) = entries[i].location.as_deref().filter(|_| (300..400).contains(&entries[i].status)) else {
            continue;
        };
        let Ok(next) = entries[i].url.join(loc) else { continue };
        if let Some(j) = (i + 1..entries.len()).find(|&j| !redirect_target[j] && same_url(&entries[j].url, &next)) {
            redirect_target[j] = true;
        }
    }

    let mut skipped: BTreeMap<&str, usize> = BTreeMap::new();
    let mut candidates: Vec<(usize, &Entry)> = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let reason = if e.resource_type == "preflight" || e.method == "OPTIONS" {
            Some("preflight (OPTIONS) requests")
        } else if matches!(e.resource_type.as_str(), "websocket" | "eventsource" | "ping" | "cspviolationreport") {
            Some("websocket/event-stream/ping requests")
        } else if redirect_target[i] {
            Some("redirect targets (stressr follows redirects itself)")
        } else if !o.keep_assets && is_asset(e) {
            Some("static assets (images, scripts, styles, fonts); use --keep-assets to keep them")
        } else if !matches!(e.method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD") {
            Some("requests with an unsupported method")
        } else {
            None
        };
        match reason {
            Some(r) => *skipped.entry(r).or_default() += 1,
            None => candidates.push((i, e)),
        }
    }
    if candidates.is_empty() {
        return Err("nothing left to import after filtering (try --keep-assets)".into());
    }

    // Filtering is relative to where the session was recorded; `--target` only changes where it runs.
    let recorded = most_common_origin(&candidates);
    let target_origin = origin(&recorded);
    let target_host = recorded.host_str().unwrap_or_default().to_string();
    let config_target = match &o.target {
        Some(t) => {
            Url::parse(t).map_err(|e| format!("bad --target: {e}"))?;
            t.trim_end_matches('/').to_string()
        }
        None => target_origin.clone(),
    };

    let mut steps: Vec<Yaml> = Vec::new();
    let mut last_kept: Option<&Entry> = None;
    let (mut with_auth, mut with_cookies) = (0, 0);
    for (_, e) in candidates {
        let same_origin = origin(&e.url) == target_origin;
        if !same_origin && !o.keep_third_party && !same_site(e.url.host_str().unwrap_or_default(), &target_host) {
            *skipped.entry("requests to other sites (use --keep-third-party to keep them)").or_default() += 1;
            continue;
        }
        let step = match build_step(e, same_origin) {
            Ok(s) => s,
            Err(why) => {
                notes.push(format!("skipped {} {}: {why}", e.method, e.url.path()));
                continue;
            }
        };
        if e.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")) {
            with_auth += 1;
        }
        if e.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie")) {
            with_cookies += 1;
        }
        if o.think {
            if let (Some(prev), Some(now)) = (last_kept, e.started) {
                if let Some(start) = prev.started {
                    let gap = now - start - prev.duration_s;
                    if gap >= 1.0 {
                        let secs = (gap.round() as u64).min(o.max_think_secs);
                        steps.push(map([("think", Yaml::from(secs))]));
                    }
                }
            }
        }
        steps.push(step);
        last_kept = Some(e);
    }
    let requests = steps.iter().filter(|s| !s.get("think").is_some()).count();
    if requests == 0 {
        return Err("nothing left to import after filtering".into());
    }

    for (what, n) in &skipped {
        notes.push(format!("dropped {n} of {what}"));
    }
    if with_cookies > 0 {
        notes.push(format!(
            "removed the Cookie header from {with_cookies} requests: stressr keeps its own cookie jar per user, so include the login in the recording"
        ));
    }
    if with_auth > 0 {
        notes.push(format!(
            "WARNING: {with_auth} requests carry an Authorization header copied from the recording. The output file contains that credential; remove it or replace it with a variable before sharing"
        ));
    }

    let doc = map([
        (
            "config",
            map([
                ("target", Yaml::from(config_target)),
                (
                    "phases",
                    Yaml::Sequence(vec![map([
                        ("duration", Yaml::from(o.duration_secs)),
                        ("arrivalRate", Yaml::from(o.rate)),
                    ])]),
                ),
            ]),
        ),
        (
            "scenarios",
            Yaml::Sequence(vec![map([("name", Yaml::from("recorded session")), ("flow", Yaml::Sequence(steps))])]),
        ),
    ]);
    let body = serde_norway::to_string(&doc).map_err(|e| e.to_string())?;
    let yaml = format!(
        "# Imported from a HAR recording by `stressr import-har`.\n\
         # Edit `phases` below (how many new users arrive per second, and for how long) before a real run,\n\
         # then check it with `stressr validate`. Values that were unique to the recorded session (ids, tokens,\n\
         # search terms) are still hard-coded: use `capture`, `variables` and `payload` to vary them.\n{body}"
    );

    // The result must be something stressr can run.
    crate::parse(&yaml).map_err(|e| format!("the generated scenario did not validate, this is a bug: {e}"))?;
    Ok(Imported { yaml, requests, notes })
}

fn parse_entry(v: &Json) -> Option<Entry> {
    let req = v.get("request")?;
    let url = Url::parse(req.get("url")?.as_str()?).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let headers = req
        .get("headers")
        .and_then(Json::as_array)
        .map(|hs| {
            hs.iter()
                .filter_map(|h| Some((h.get("name")?.as_str()?.to_string(), h.get("value")?.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let resp = v.get("response");
    let location = resp
        .and_then(|r| r.get("headers"))
        .and_then(Json::as_array)
        .and_then(|hs| {
            hs.iter().find(|h| h.get("name").and_then(Json::as_str).is_some_and(|n| n.eq_ignore_ascii_case("location")))
        })
        .and_then(|h| h.get("value")?.as_str())
        .or_else(|| resp.and_then(|r| r.get("redirectURL")?.as_str()).filter(|s| !s.is_empty()))
        .map(str::to_string);
    Some(Entry {
        started: v.get("startedDateTime").and_then(Json::as_str).and_then(parse_iso),
        duration_s: v.get("time").and_then(Json::as_f64).unwrap_or(0.0).max(0.0) / 1000.0,
        method: req.get("method").and_then(Json::as_str).unwrap_or("GET").to_ascii_uppercase(),
        url,
        headers,
        post: req.get("postData").cloned(),
        status: resp.and_then(|r| r.get("status")).and_then(Json::as_u64).unwrap_or(0) as u16,
        location,
        resource_type: v.get("_resourceType").and_then(Json::as_str).unwrap_or("").to_ascii_lowercase(),
        response_mime: resp
            .and_then(|r| r.pointer("/content/mimeType"))
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_ascii_lowercase(),
    })
}

fn build_step(e: &Entry, same_origin: bool) -> Result<Yaml, String> {
    let url = if same_origin {
        let mut p = e.url.path().to_string();
        if let Some(q) = e.url.query() {
            p.push('?');
            p.push_str(q);
        }
        p
    } else {
        let mut u = e.url.clone();
        u.set_fragment(None);
        u.to_string()
    };
    if url.contains("{{") {
        return Err("the URL contains `{{`, which stressr would read as a template".into());
    }

    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in &e.headers {
        let lk = k.to_ascii_lowercase();
        if k.starts_with(':') || lk.starts_with("sec-") || DROPPED_HEADERS.contains(&lk.as_str()) {
            continue;
        }
        if v.contains("{{") {
            return Err(format!("header `{k}` contains `{{{{`, which stressr would read as a template"));
        }
        headers.insert(lk, v.clone());
    }

    let mut req = Mapping::new();
    req.insert("url".into(), Yaml::from(url));
    req.insert("name".into(), Yaml::from(format!("{} {}", e.method, e.url.path())));

    if let Some(post) = &e.post {
        let mime = post.get("mimeType").and_then(Json::as_str).unwrap_or("").to_ascii_lowercase();
        let text = post.get("text").and_then(Json::as_str).unwrap_or("");
        let params = post.get("params").and_then(Json::as_array);
        let ctype = |m: &str| mime.split(';').next().unwrap_or("").trim() == m;

        if ctype("application/json") && serde_json::from_str::<Json>(text).is_ok() {
            if text.contains("{{") {
                return Err("the JSON body contains `{{`, which stressr would read as a template".into());
            }
            let v: Json = serde_json::from_str(text).map_err(|e| e.to_string())?;
            req.insert("json".into(), serde_norway::to_value(&v).map_err(|e| e.to_string())?);
            headers.remove("content-type"); // the engine sets it for json bodies
        } else if ctype("application/x-www-form-urlencoded") {
            let pairs: Vec<(String, String)> = match params {
                Some(ps) if !ps.is_empty() => ps
                    .iter()
                    .filter_map(|p| {
                        Some((
                            p.get("name")?.as_str()?.to_string(),
                            p.get("value").and_then(Json::as_str).unwrap_or("").to_string(),
                        ))
                    })
                    .collect(),
                _ => url::form_urlencoded::parse(text.as_bytes()).into_owned().collect(),
            };
            let mut form = BTreeMap::new();
            let mut dup = false;
            for (k, v) in pairs {
                dup |= form.insert(k, v).is_some();
            }
            if dup || form.values().chain(form.keys()).any(|s| s.contains("{{")) {
                return Err("the form has repeated fields or `{{`, which a `form` map cannot hold".into());
            }
            req.insert("form".into(), serde_norway::to_value(&form).map_err(|e| e.to_string())?);
            headers.remove("content-type");
        } else if ctype("multipart/form-data") {
            let ps = params.cloned().unwrap_or_default();
            if ps.iter().any(|p| p.get("fileName").is_some()) || ps.is_empty() {
                return Err("it uploads a file or has no parsed fields; add a `formData` step by hand".into());
            }
            let mut fields = BTreeMap::new();
            for p in &ps {
                let (Some(k), v) =
                    (p.get("name").and_then(Json::as_str), p.get("value").and_then(Json::as_str).unwrap_or(""))
                else {
                    continue;
                };
                if k.contains("{{") || v.contains("{{") {
                    return Err("a field contains `{{`, which stressr would read as a template".into());
                }
                fields.insert(k.to_string(), v.to_string());
            }
            req.insert("formData".into(), serde_norway::to_value(&fields).map_err(|e| e.to_string())?);
            headers.remove("content-type"); // the boundary is generated per request
        } else if !text.is_empty() {
            if text.contains("{{") {
                return Err("the body contains `{{`, which stressr would read as a template".into());
            }
            req.insert("body".into(), Yaml::from(text.to_string()));
        }
    }

    if !headers.is_empty() {
        req.insert("headers".into(), serde_norway::to_value(&headers).map_err(|e| e.to_string())?);
    }
    Ok(map([(e.method.to_ascii_lowercase().as_str(), Yaml::Mapping(req))]))
}

fn map<const N: usize>(pairs: [(&str, Yaml); N]) -> Yaml {
    Yaml::Mapping(pairs.into_iter().map(|(k, v)| (Yaml::from(k), v)).collect())
}

fn origin(u: &Url) -> String {
    u.origin().ascii_serialization()
}

fn same_url(a: &Url, b: &Url) -> bool {
    let strip = |u: &Url| {
        let mut u = u.clone();
        u.set_fragment(None);
        u.to_string()
    };
    strip(a) == strip(b)
}

fn is_asset(e: &Entry) -> bool {
    if ASSET_TYPES.contains(&e.resource_type.as_str()) {
        return true;
    }
    if matches!(e.resource_type.as_str(), "document" | "xhr" | "fetch") {
        return false;
    }
    if ASSET_MIME_PREFIXES.iter().any(|p| e.response_mime.starts_with(p)) || e.response_mime.contains("javascript") {
        return true;
    }
    let path = e.url.path().to_ascii_lowercase();
    path.rsplit_once('.').is_some_and(|(_, ext)| ASSET_EXTENSIONS.contains(&ext))
}

fn most_common_origin(candidates: &[(usize, &Entry)]) -> Url {
    let mut counts: Vec<(String, usize, &Url)> = Vec::new();
    for (_, e) in candidates {
        let o = origin(&e.url);
        match counts.iter_mut().find(|c| c.0 == o) {
            Some(c) => c.1 += 1,
            None => counts.push((o, 1, &e.url)),
        }
    }
    // earliest origin wins a tie, since `max_by_key` keeps the last maximum
    let best = counts.iter().rev().max_by_key(|c| c.1).expect("candidates is not empty");
    best.2.clone()
}

/// Same registrable-ish site: shares the last two host labels (`api.shop.com` ~ `www.shop.com`).
/// There is no public-suffix list, so `a.co.uk` and `b.co.uk` count as the same site.
fn same_site(host: &str, target_host: &str) -> bool {
    if host == target_host {
        return true;
    }
    let base = |h: &str| -> String {
        let labels: Vec<&str> = h.split('.').collect();
        if labels.len() < 2 || h.parse::<std::net::IpAddr>().is_ok() {
            return h.to_string();
        }
        labels[labels.len() - 2..].join(".")
    };
    base(host) == base(target_host)
}

/// `2026-12-11T14:30:00.123+01:00` or `...Z`, as epoch seconds.
fn parse_iso(s: &str) -> Option<f64> {
    let s = s.trim();
    let (main, offset_s) = if let Some(m) = s.strip_suffix(['Z', 'z']) {
        (m.to_string(), 0.0)
    } else {
        let at = s.rfind(['+', '-']).filter(|&i| i > 10)?;
        let (m, off) = s.split_at(at);
        let sign = if off.starts_with('-') { -1.0 } else { 1.0 };
        let (h, mi) = off[1..].split_once(':').unwrap_or((&off[1..3.min(off.len())], off.get(3..5).unwrap_or("00")));
        (m.to_string(), sign * (h.parse::<f64>().ok()? * 3600.0 + mi.parse::<f64>().ok()? * 60.0))
    };
    Some(parse_utc(&main)? - offset_s)
}

/// `YYYY-MM-DDTHH:MM:SS` with optional fractional seconds, read as UTC, as epoch seconds.
fn parse_utc(s: &str) -> Option<f64> {
    let (date, time) = s.split_once(['T', 't'])?;
    let d: Vec<&str> = date.split('-').collect();
    let t: Vec<&str> = time.split(':').collect();
    if d.len() != 3 || t.len() != 3 {
        return None;
    }
    let (y, mo, da): (i64, i64, i64) = (d[0].parse().ok()?, d[1].parse().ok()?, d[2].parse().ok()?);
    let (h, mi): (i64, i64) = (t[0].parse().ok()?, t[1].parse().ok()?);
    let sec: f64 = t[2].parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&da) || !(0..24).contains(&h) || !(0..60).contains(&mi) {
        return None;
    }
    // days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days as f64 * 86400.0 + (h * 3600 + mi * 60) as f64 + sec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(method: &str, url: &str, rtype: &str, status: u16, at: &str) -> Json {
        json!({
            "startedDateTime": at, "time": 100.0, "_resourceType": rtype,
            "request": { "method": method, "url": url, "headers": [
                {"name": "Host", "value": "x"}, {"name": "Cookie", "value": "sid=1"},
                {"name": "Accept", "value": "text/html"}, {"name": "sec-fetch-mode", "value": "navigate"},
                {"name": ":authority", "value": "x"}] },
            "response": { "status": status, "headers": [], "content": { "mimeType": "text/html" } }
        })
    }

    fn opts() -> Options {
        Options {
            target: None,
            rate: 2.0,
            duration_secs: 30,
            think: false,
            max_think_secs: 30,
            keep_assets: false,
            keep_third_party: false,
        }
    }

    fn sample() -> String {
        let mut old = entry("GET", "https://shop.example.com/old", "document", 302, "2026-01-01T10:00:01Z");
        old["response"]["headers"] = json!([{"name": "Location", "value": "/new"}]);
        let mut login = entry("POST", "https://shop.example.com/api/login", "xhr", 200, "2026-01-01T10:00:03Z");
        login["request"]["postData"] =
            json!({"mimeType": "application/json; charset=utf-8", "text": "{\"user\":\"ann\",\"n\":1}"});
        login["request"]["headers"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "Content-Type", "value": "application/json; charset=utf-8"}));
        let mut cart = entry("POST", "https://shop.example.com/cart", "fetch", 200, "2026-01-01T10:00:04Z");
        cart["request"]["postData"] = json!({"mimeType": "application/x-www-form-urlencoded", "text": "a=1&b=x%20y",
            "params": [{"name": "a", "value": "1"}, {"name": "b", "value": "x y"}]});
        let mut tpl = entry("GET", "https://shop.example.com/tpl?x={{id}}", "xhr", 200, "2026-01-01T10:00:05Z");
        tpl["request"]["url"] = json!("https://shop.example.com/tpl?x={{id}}");
        json!({"log": {"entries": [
            entry("GET", "https://shop.example.com/", "document", 200, "2026-01-01T10:00:00Z"),
            entry("GET", "https://shop.example.com/static/app.js", "script", 200, "2026-01-01T10:00:00.5Z"),
            entry("GET", "https://www.google-analytics.com/collect", "xhr", 200, "2026-01-01T10:00:00.6Z"),
            old,
            entry("GET", "https://shop.example.com/new", "document", 200, "2026-01-01T10:00:01.2Z"),
            login,
            cart,
            tpl,
            entry("OPTIONS", "https://api.shop.example.com/items", "preflight", 204, "2026-01-01T10:00:05.5Z"),
            entry("GET", "https://api.shop.example.com/items?x=1", "xhr", 200, "2026-01-01T10:00:10Z"),
        ]}})
        .to_string()
    }

    #[test]
    fn filters_noise_and_builds_a_valid_scenario() {
        let out = convert(&sample(), &opts()).unwrap();
        let parsed = crate::parse(&out.yaml).unwrap();
        assert_eq!(parsed.script.config.target, "https://shop.example.com");
        assert_eq!(out.requests, 5, "/, /old, login, cart, api items:\n{}", out.yaml);
        let names: Vec<String> = parsed.script.scenarios[0]
            .flow
            .iter()
            .map(|s| match s {
                crate::Step::Request(r) => r.url.clone(),
                _ => "think".into(),
            })
            .collect();
        assert_eq!(names, ["/", "/old", "/api/login", "/cart", "https://api.shop.example.com/items?x=1"]);
        let notes = out.notes.join("\n");
        assert!(
            notes.contains("static assets") && notes.contains("other sites") && notes.contains("redirect targets"),
            "{notes}"
        );
        assert!(notes.contains("preflight") && notes.contains("skipped GET /tpl"), "{notes}");
        assert!(notes.contains("Cookie header"), "{notes}");
        assert!(!out.yaml.contains("sid=1") && !out.yaml.contains("sec-fetch") && !out.yaml.contains(":authority"));
    }

    #[test]
    fn bodies_become_json_or_form_and_headers_are_tidied() {
        let out = convert(&sample(), &opts()).unwrap();
        let p = crate::parse(&out.yaml).unwrap();
        let reqs: Vec<&crate::Request> = p.script.scenarios[0]
            .flow
            .iter()
            .filter_map(|s| if let crate::Step::Request(r) = s { Some(&**r) } else { None })
            .collect();
        assert!(matches!(&reqs[2].body, crate::Body::Json(j) if j["user"] == "ann" && j["n"] == 1));
        assert!(!reqs[2].headers.contains_key("content-type"), "the engine sets it for json");
        assert!(matches!(&reqs[3].body, crate::Body::Form(f) if f["b"] == "x y"));
        assert_eq!(reqs[0].headers.get("accept").map(String::as_str), Some("text/html"));
        assert!(!reqs[0].headers.contains_key("host"));
    }

    #[test]
    fn think_steps_come_from_recorded_gaps() {
        let out = convert(&sample(), &Options { think: true, max_think_secs: 4, ..opts() }).unwrap();
        let p = crate::parse(&out.yaml).unwrap();
        let thinks: Vec<_> = p.script.scenarios[0]
            .flow
            .iter()
            .filter_map(|s| if let crate::Step::Think(d) = s { Some(d.as_secs()) } else { None })
            .collect();
        // gaps: 1s->3s before login (2s - 0.1), and 4s->10s before the api call (capped at 4)
        assert_eq!(thinks, vec![2, 4], "{}", out.yaml);
    }

    #[test]
    fn options_change_what_is_kept() {
        let all = convert(&sample(), &Options { keep_assets: true, keep_third_party: true, ..opts() }).unwrap();
        assert!(all.requests > 5);
        let t = convert(&sample(), &Options { target: Some("https://staging.example.org".into()), ..opts() }).unwrap();
        let p = crate::parse(&t.yaml).unwrap();
        assert_eq!(p.script.config.target, "https://staging.example.org");
    }

    #[test]
    fn authorization_is_kept_but_flagged() {
        let mut har: Json = serde_json::from_str(&sample()).unwrap();
        har["log"]["entries"][0]["request"]["headers"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "Authorization", "value": "Bearer abc"}));
        let out = convert(&har.to_string(), &opts()).unwrap();
        assert!(out.yaml.contains("Bearer abc"));
        assert!(out.notes.iter().any(|n| n.contains("WARNING") && n.contains("Authorization")));
    }

    #[test]
    fn bad_input_is_a_clear_error() {
        assert!(convert("nope", &opts()).unwrap_err().contains("not valid JSON"));
        assert!(convert("{}", &opts()).unwrap_err().contains("HAR"));
        assert!(convert("{\"log\":{\"entries\":[]}}", &opts()).unwrap_err().contains("no entries"));
    }

    #[test]
    fn iso_times_and_site_matching() {
        assert_eq!(parse_iso("1970-01-01T00:00:10.5Z"), Some(10.5));
        assert_eq!(parse_iso("1970-01-01T01:00:00+01:00"), Some(0.0));
        assert_eq!(parse_iso("1970-01-01T00:00:00-02:00"), Some(7200.0));
        assert!(same_site("api.shop.com", "www.shop.com"));
        assert!(!same_site("google.com", "shop.com"));
        assert!(same_site("10.0.0.1", "10.0.0.1") && !same_site("10.0.0.2", "10.0.0.1"));
    }
}
