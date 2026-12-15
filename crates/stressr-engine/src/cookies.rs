//! A small per-virtual-user cookie jar.
//!
//! Follows RFC 6265 for the parts that matter to load tests: host-only vs domain cookies,
//! path matching, `Secure`, `Max-Age`/`Expires` (including deletion). It has no public-suffix
//! list, so a site can set a cookie for a suffix like `co.uk`; that cannot hurt a test run.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Bound on memory per virtual user; the oldest cookie is dropped first.
const MAX_COOKIES: usize = 128;

#[derive(Debug, Default)]
pub(crate) struct Jar {
    cookies: Vec<Stored>,
}

#[derive(Debug)]
struct Stored {
    name: String,
    value: String,
    domain: String,
    host_only: bool,
    path: String,
    secure: bool,
    expires: Option<SystemTime>,
}

impl Jar {
    /// Record one `Set-Cookie` header received from `host` for a request to `req_path`.
    pub(crate) fn store(&mut self, set_cookie: &str, host: &str, req_path: &str, now: SystemTime) {
        let Ok(c) = cookie::Cookie::parse(set_cookie.to_string()) else { return };
        let host = host.to_ascii_lowercase();

        let (domain, host_only) = match c.domain() {
            Some(d) => {
                let d = d.trim_start_matches('.').to_ascii_lowercase();
                if d.is_empty() || !domain_match(&host, &d) {
                    return; // a site may only set cookies for itself or a parent domain
                }
                (d, false)
            }
            None => (host, true),
        };
        let path = match c.path() {
            Some(p) if p.starts_with('/') => p.to_string(),
            _ => default_path(req_path),
        };

        // Max-Age wins over Expires.
        let expires = if let Some(age) = c.max_age() {
            let secs = age.whole_seconds();
            Some(if secs <= 0 { UNIX_EPOCH } else { now + Duration::from_secs(secs as u64) })
        } else {
            c.expires_datetime().map(|t| {
                let ts = t.unix_timestamp();
                if ts <= 0 {
                    UNIX_EPOCH
                } else {
                    UNIX_EPOCH + Duration::from_secs(ts as u64)
                }
            })
        };

        self.cookies.retain(|k| !(k.name == c.name() && k.domain == domain && k.path == path));
        if expires.is_some_and(|e| e <= now) {
            return; // an expired cookie is a deletion
        }
        if self.cookies.len() >= MAX_COOKIES {
            self.cookies.remove(0);
        }
        self.cookies.push(Stored {
            name: c.name().to_string(),
            value: c.value().to_string(),
            domain,
            host_only,
            path,
            secure: c.secure().unwrap_or(false),
            expires,
        });
    }

    /// Set a cookie from the script (`cookie:` on a request); it applies to `host` and all paths.
    pub(crate) fn set(&mut self, name: &str, value: &str, host: &str) {
        let host = host.to_ascii_lowercase();
        self.cookies.retain(|k| !(k.name == name && k.domain == host && k.path == "/"));
        if self.cookies.len() >= MAX_COOKIES {
            self.cookies.remove(0);
        }
        self.cookies.push(Stored {
            name: name.to_string(),
            value: value.to_string(),
            domain: host,
            host_only: true,
            path: "/".into(),
            secure: false,
            expires: None,
        });
    }

    /// The `Cookie` header value for a request, if any cookie applies.
    pub(crate) fn header(&self, host: &str, path: &str, https: bool, now: SystemTime) -> Option<String> {
        let host = host.to_ascii_lowercase();
        let mut hits: Vec<&Stored> = self
            .cookies
            .iter()
            .filter(|k| {
                (if k.host_only { host == k.domain } else { domain_match(&host, &k.domain) })
                    && path_match(path, &k.path)
                    && (https || !k.secure)
                    && k.expires.is_none_or(|e| e > now)
            })
            .collect();
        if hits.is_empty() {
            return None;
        }
        // Longer paths first; the sort is stable, so older cookies stay ahead on ties.
        hits.sort_by_key(|k| std::cmp::Reverse(k.path.len()));
        Some(hits.iter().map(|k| format!("{}={}", k.name, k.value)).collect::<Vec<_>>().join("; "))
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.cookies.len()
    }
}

fn domain_match(host: &str, domain: &str) -> bool {
    host == domain
        || (host.len() > domain.len()
            && host.ends_with(domain)
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

fn path_match(req: &str, cookie: &str) -> bool {
    req == cookie
        || (req.starts_with(cookie) && (cookie.ends_with('/') || req.as_bytes().get(cookie.len()) == Some(&b'/')))
}

fn default_path(req_path: &str) -> String {
    match req_path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => req_path[..i].to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    #[test]
    fn host_only_cookie_is_not_sent_to_subdomains() {
        let mut j = Jar::default();
        j.store("sid=abc", "example.com", "/login", now());
        assert_eq!(j.header("example.com", "/x", true, now()).as_deref(), Some("sid=abc"));
        assert_eq!(j.header("api.example.com", "/x", true, now()), None);
    }

    #[test]
    fn domain_cookie_reaches_subdomains_but_foreign_domains_are_refused() {
        let mut j = Jar::default();
        j.store("a=1; Domain=example.com", "www.example.com", "/", now());
        assert_eq!(j.header("api.example.com", "/", false, now()).as_deref(), Some("a=1"));
        assert_eq!(j.header("example.org", "/", false, now()), None);
        j.store("evil=1; Domain=other.com", "www.example.com", "/", now());
        assert_eq!(j.len(), 1);
        j.store("x=1; Domain=ample.com", "example.com", "/", now());
        assert_eq!(j.len(), 1, "suffix without a dot boundary must not match");
    }

    #[test]
    fn path_and_secure_rules() {
        let mut j = Jar::default();
        j.store("p=1; Path=/app", "h", "/", now());
        j.store("s=1; Secure", "h", "/", now());
        assert_eq!(j.header("h", "/app/x", true, now()).as_deref(), Some("p=1; s=1"));
        assert_eq!(j.header("h", "/application", true, now()).as_deref(), Some("s=1"));
        assert_eq!(j.header("h", "/app", false, now()).as_deref(), Some("p=1"));
    }

    #[test]
    fn default_path_comes_from_the_request_path() {
        let mut j = Jar::default();
        j.store("d=1", "h", "/shop/cart/add", now());
        assert_eq!(j.header("h", "/shop/cart/view", false, now()).as_deref(), Some("d=1"));
        assert_eq!(j.header("h", "/shop", false, now()), None);
    }

    #[test]
    fn replace_expire_and_delete() {
        let mut j = Jar::default();
        j.store("t=1", "h", "/", now());
        j.store("t=2", "h", "/", now());
        assert_eq!(j.header("h", "/", false, now()).as_deref(), Some("t=2"));
        j.store("m=1; Max-Age=60", "h", "/", now());
        assert!(j.header("h", "/", false, now() + Duration::from_secs(30)).unwrap().contains("m=1"));
        assert!(!j.header("h", "/", false, now() + Duration::from_secs(61)).unwrap().contains("m=1"));
        j.store("t=gone; Max-Age=0", "h", "/", now());
        assert!(!j.header("h", "/", false, now()).unwrap_or_default().contains("t="));
        j.store("o=1; Expires=Thu, 01 Jan 1970 00:00:01 GMT", "h", "/", now());
        assert!(!j.header("h", "/", false, now()).unwrap_or_default().contains("o="));
    }

    #[test]
    fn script_cookies_and_bound() {
        let mut j = Jar::default();
        j.set("k", "v", "H");
        assert_eq!(j.header("h", "/any", false, now()).as_deref(), Some("k=v"));
        for i in 0..300 {
            j.store(&format!("c{i}=1"), "h", "/", now());
        }
        assert!(j.len() <= MAX_COOKIES);
    }
}
