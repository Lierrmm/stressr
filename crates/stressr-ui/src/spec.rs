//! The quick-test form as data, and its conversion to a scenario file.

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    pub const ALL: [Method; 5] = [Method::Get, Method::Post, Method::Put, Method::Patch, Method::Delete];

    pub fn label(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Method::Get => "get",
            Method::Post => "post",
            Method::Put => "put",
            Method::Patch => "patch",
            Method::Delete => "delete",
        }
    }

    pub fn has_body(self) -> bool {
        matches!(self, Method::Post | Method::Put | Method::Patch)
    }

    pub fn next(self) -> Method {
        let i = Method::ALL.iter().position(|m| *m == self).unwrap_or(0);
        Method::ALL[(i + 1) % Method::ALL.len()]
    }
}

pub struct ReqSpec {
    pub method: Method,
    pub path: String,
    pub body: String,
}

pub struct QuickSpec {
    pub site: String,
    pub requests: Vec<ReqSpec>,
    pub headers: Vec<(String, String)>,
    pub rate: f64,
    pub duration: String,
    pub ramp: String,
    pub think: f64,
    pub max_error_pct: Option<f64>,
    pub p99_ms: Option<f64>,
}

/// "30", "30s", "2m", "1h", "1m30s" -> seconds.
pub fn parse_secs(s: &str) -> Option<f64> {
    let s = s.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    let mut total = 0.0;
    let mut num = String::new();
    let mut seen_unit = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
        } else if c.is_alphabetic() {
            let mut unit = c.to_string();
            while let Some(n) = chars.peek() {
                if n.is_alphabetic() {
                    unit.push(*n);
                    chars.next();
                } else {
                    break;
                }
            }
            let v: f64 = num.parse().ok()?;
            num.clear();
            total += v * match unit.as_str() {
                "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
                "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
                "h" | "hr" | "hour" | "hours" => 3600.0,
                _ => return None,
            };
            seen_unit = true;
        } else if c != ' ' {
            return None;
        }
    }
    if !num.is_empty() {
        let v: f64 = num.parse().ok()?;
        total += v; // a bare number is seconds
        seen_unit = true;
    }
    seen_unit.then_some(total)
}

fn q(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn normalise_site(site: &str) -> String {
    let s = site.trim().trim_end_matches('/').to_string();
    if s.contains("://") { s } else { format!("https://{s}") }
}

pub fn is_local(site: &str) -> bool {
    let s = normalise_site(site).to_lowercase();
    let host = s.split("://").nth(1).unwrap_or("").split(['/', ':']).next().unwrap_or("").to_string();
    host == "localhost"
        || host.starts_with("127.")
        || host.starts_with("10.")
        || host.starts_with("192.168.")
        || host.ends_with(".local")
        || host == "[::1]"
}

pub struct Estimate {
    pub users: f64,
    pub requests: f64,
    pub seconds: f64,
}

impl QuickSpec {
    pub fn estimate(&self) -> Option<Estimate> {
        let dur = parse_secs(&self.duration)?;
        let ramp = if self.ramp.trim().is_empty() { 0.0 } else { parse_secs(&self.ramp)? };
        let users = self.rate * dur + self.rate * ramp / 2.0;
        Some(Estimate { users, requests: users * self.requests.len() as f64, seconds: dur + ramp })
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.site.trim().is_empty() {
            return Err("Enter the site to test, for example https://example.com".into());
        }
        if !(self.rate > 0.0 && self.rate.is_finite()) {
            return Err("Rate must be a number greater than 0".into());
        }
        if parse_secs(&self.duration).is_none_or(|d| d <= 0.0) {
            return Err("Duration should look like 30s, 2m or 1h".into());
        }
        if !self.ramp.trim().is_empty() && parse_secs(&self.ramp).is_none() {
            return Err("Ramp-up should look like 20s or 1m (or be empty)".into());
        }
        if self.requests.is_empty() {
            return Err("Add at least one request".into());
        }
        if self.requests.iter().any(|r| r.path.trim().is_empty()) {
            return Err("Every request needs a path, for example /".into());
        }
        for (i, r) in self.requests.iter().enumerate() {
            if r.method.has_body()
                && !r.body.trim().is_empty()
                && let Err(e) = serde_json::from_str::<serde_json::Value>(r.body.trim())
            {
                return Err(format!(
                    "The body of request {} ({} {}) is not valid JSON: {e}",
                    i + 1,
                    r.method.label(),
                    r.path.trim()
                ));
            }
        }
        Ok(())
    }

    pub fn to_yaml(&self) -> Result<String, String> {
        self.validate()?;
        let mut y = String::new();
        y.push_str("config:\n");
        y.push_str(&format!("  target: {}\n", q(&normalise_site(&self.site))));
        y.push_str("  phases:\n");
        if let Some(r) = parse_secs(&self.ramp).filter(|r| *r > 0.0) {
            y.push_str(&format!(
                "    - name: ramp up\n      duration: {}\n      arrivalRate: 1\n      rampTo: {}\n",
                q(&format!("{}s", r.round() as u64)),
                self.rate
            ));
        }
        y.push_str(&format!(
            "    - name: steady\n      duration: {}\n      arrivalRate: {}\n",
            q(self.duration.trim()),
            self.rate
        ));
        if !self.headers.is_empty() {
            y.push_str("  defaults:\n    headers:\n");
            for (k, v) in &self.headers {
                y.push_str(&format!("      {}: {}\n", q(k), q(v)));
            }
        }
        if self.max_error_pct.is_some() || self.p99_ms.is_some() {
            y.push_str("  ensure:\n");
            if let Some(e) = self.max_error_pct {
                y.push_str(&format!("    maxErrorRate: {e}\n"));
            }
            if let Some(p) = self.p99_ms {
                y.push_str(&format!("    thresholds:\n      - http.response_time.p99: {p}\n"));
            }
        }
        y.push_str("scenarios:\n  - name: quick test\n    flow:\n");
        for (i, r) in self.requests.iter().enumerate() {
            if i > 0 && self.think > 0.0 {
                y.push_str(&format!("      - think: {}\n", self.think));
            }
            let path = if r.path.trim().starts_with('/') || r.path.contains("://") {
                r.path.trim().to_string()
            } else {
                format!("/{}", r.path.trim())
            };
            let mut step = format!("      - {}: {{ url: {}", r.method.key(), q(&path));
            if r.method.has_body() && !r.body.trim().is_empty() {
                step.push_str(&format!(", json: {}", r.body.trim()));
            }
            step.push_str(" }\n");
            y.push_str(&step);
        }
        Ok(y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> QuickSpec {
        QuickSpec {
            site: "example.com/".into(),
            requests: vec![
                ReqSpec { method: Method::Get, path: "/".into(), body: String::new() },
                ReqSpec {
                    method: Method::Post,
                    path: "api/orders".into(),
                    body: "{\"sku\": \"a\", \"qty\": 2}".into(),
                },
            ],
            headers: vec![("Authorization".into(), "Bearer \"x\"".into())],
            rate: 12.5,
            duration: "90s".into(),
            ramp: "20s".into(),
            think: 0.5,
            max_error_pct: Some(1.0),
            p99_ms: Some(800.0),
        }
    }

    #[test]
    fn durations_parse() {
        assert_eq!(parse_secs("30"), Some(30.0));
        assert_eq!(parse_secs("30s"), Some(30.0));
        assert_eq!(parse_secs("2m"), Some(120.0));
        assert_eq!(parse_secs("1h30m"), Some(5400.0));
        assert_eq!(parse_secs("1.5 min"), Some(90.0));
        assert_eq!(parse_secs(""), None);
        assert_eq!(parse_secs("abc"), None);
        assert_eq!(parse_secs("5 parsecs"), None);
    }

    #[test]
    fn generated_scenario_is_accepted_by_the_parser() {
        let yaml = spec().to_yaml().unwrap();
        let parsed = stressr_script::parse(&yaml).unwrap_or_else(|e| panic!("{e}\n{yaml}"));
        assert_eq!(parsed.script.config.target, "https://example.com");
        assert_eq!(parsed.script.config.phases.len(), 2, "ramp and steady");
        assert_eq!(parsed.script.scenarios[0].flow.len(), 3, "two requests and a think step");
        assert!(parsed.script.total_duration().as_secs() == 110);
    }

    #[test]
    fn a_broken_json_body_is_explained_before_running() {
        let mut s = spec();
        s.requests[1].body = "{bad json".into();
        let e = s.to_yaml().unwrap_err();
        assert!(e.contains("request 2") && e.contains("not valid JSON"), "{e}");
        // a body on a GET is ignored, so it is not validated
        s.requests[1].method = Method::Get;
        assert!(s.to_yaml().is_ok());
    }

    #[test]
    fn minimal_scenario_has_no_optional_sections() {
        let mut s = spec();
        s.ramp.clear();
        s.headers.clear();
        s.max_error_pct = None;
        s.p99_ms = None;
        s.requests.truncate(1);
        let yaml = s.to_yaml().unwrap();
        assert!(!yaml.contains("ensure") && !yaml.contains("defaults") && !yaml.contains("rampTo"));
        stressr_script::parse(&yaml).unwrap();
    }

    #[test]
    fn bad_input_is_explained() {
        let mut s = spec();
        s.site.clear();
        assert!(s.to_yaml().unwrap_err().contains("site"));
        let mut s = spec();
        s.rate = f64::NAN;
        assert!(s.to_yaml().unwrap_err().contains("Rate"));
        let mut s = spec();
        s.duration = "soon".into();
        assert!(s.to_yaml().unwrap_err().contains("Duration"));
        let mut s = spec();
        s.requests.clear();
        assert!(s.to_yaml().unwrap_err().contains("request"));
    }

    #[test]
    fn estimate_counts_the_ramp() {
        let e = spec().estimate().unwrap();
        assert_eq!(e.seconds, 110.0);
        assert!((e.users - (12.5 * 90.0 + 12.5 * 20.0 / 2.0)).abs() < 1e-9);
        assert!((e.requests - e.users * 2.0).abs() < 1e-9);
    }

    #[test]
    fn local_hosts_skip_the_ownership_prompt() {
        assert!(is_local("http://127.0.0.1:8787"));
        assert!(is_local("localhost:3000"));
        assert!(is_local("http://192.168.1.20"));
        assert!(!is_local("https://example.com"));
        assert!(!is_local("example.com"));
    }
}
