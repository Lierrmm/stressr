//! `{{ variable }}` templates and built-in helpers.
//!
//! Helpers: `$uuid` (one value per virtual user), `$randomNumber(min, max)`,
//! `$randomString()` / `$randomString(length)` (default length 10).

use crate::rng::Rng;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Lit(String),
    Var(String),
    Uuid,
    RandomNumber(i64, i64),
    RandomString(usize),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Template {
    pub parts: Vec<Part>,
}

impl Template {
    pub fn parse(s: &str) -> Result<Template, String> {
        let mut parts = Vec::new();
        let mut rest = s;
        while let Some(start) = rest.find("{{") {
            if start > 0 {
                parts.push(Part::Lit(rest[..start].to_string()));
            }
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else {
                return Err(format!("unterminated `{{{{` in `{s}`"));
            };
            let name = after[..end].trim();
            if name.is_empty() {
                return Err(format!("empty `{{{{ }}}}` in `{s}`"));
            }
            parts.push(if let Some(h) = name.strip_prefix('$') { helper(h)? } else { Part::Var(name.to_string()) });
            rest = &after[end + 2..];
        }
        if !rest.is_empty() {
            parts.push(Part::Lit(rest.to_string()));
        }
        Ok(Template { parts })
    }

    pub fn is_literal(&self) -> bool {
        self.parts.iter().all(|p| matches!(p, Part::Lit(_)))
    }

    /// Names of user variables referenced (not helpers).
    pub fn vars(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().filter_map(|p| match p {
            Part::Var(v) => Some(v.as_str()),
            _ => None,
        })
    }

    /// Render with the given variables. Undefined variables render as an empty
    /// string and are counted in `missing`.
    pub fn render(&self, vars: &HashMap<String, String>, rng: &mut Rng, missing: &mut u32) -> String {
        let mut out = String::new();
        for p in &self.parts {
            match p {
                Part::Lit(s) => out.push_str(s),
                Part::Var(name) => match vars.get(name) {
                    Some(v) => out.push_str(v),
                    None => *missing += 1,
                },
                // One uuid per virtual user: the engine stores it under `$uuid`.
                Part::Uuid => match vars.get("$uuid") {
                    Some(u) => out.push_str(u),
                    None => out.push_str(&uuid_v4(rng)),
                },
                Part::RandomNumber(lo, hi) => out.push_str(&rng.range(*lo, *hi).to_string()),
                Part::RandomString(n) => {
                    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
                    for _ in 0..*n {
                        out.push(CHARS[rng.index(CHARS.len())] as char);
                    }
                }
            }
        }
        out
    }
}

fn helper(h: &str) -> Result<Part, String> {
    let h = h.trim();
    let (name, args) = match h.split_once('(') {
        Some((n, rest)) => {
            let Some(args) = rest.strip_suffix(')') else {
                return Err(format!("helper `${h}` is missing a closing `)`"));
            };
            (n.trim(), Some(args))
        }
        None => (h, None),
    };
    let ints = |args: Option<&str>| -> Result<Vec<i64>, String> {
        args.unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.parse::<i64>().map_err(|_| format!("helper `${name}` expects whole-number arguments, got `{s}`"))
            })
            .collect()
    };
    match (name, args) {
        ("uuid", None) => Ok(Part::Uuid),
        ("randomNumber", _) => match ints(args)?.as_slice() {
            [lo, hi] if lo <= hi => Ok(Part::RandomNumber(*lo, *hi)),
            _ => Err("`$randomNumber(min, max)` needs two whole numbers with min <= max".into()),
        },
        // The parentheses are required; the length defaults to 10.
        ("randomString", Some(_)) => match ints(args)?.as_slice() {
            [] => Ok(Part::RandomString(10)),
            [n] if (1..=4096).contains(n) => Ok(Part::RandomString(*n as usize)),
            _ => Err("`$randomString(length)` needs a length between 1 and 4096".into()),
        },
        _ => Err(format!(
            "unknown helper `${h}` (available: $uuid, $randomNumber(min, max), $randomString(), $randomString(length))"
        )),
    }
}

/// A random version-4 UUID.
pub fn uuid_v4(rng: &mut Rng) -> String {
    let (a, b) = (rng.next_u64(), rng.next_u64());
    let a = (a & 0xFFFF_FFFF_FFFF_0FFF) | 0x0000_0000_0000_4000; // version 4
    let b = (b & 0x3FFF_FFFF_FFFF_FFFF) | 0x8000_0000_0000_0000; // variant 10
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        (a >> 32) as u32,
        (a >> 16) as u16,
        a as u16,
        (b >> 48) as u16,
        b & 0x0000_FFFF_FFFF_FFFF
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(t: &str, vars: &[(&str, &str)]) -> (String, u32) {
        let v: HashMap<_, _> = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let mut missing = 0;
        let s = Template::parse(t).unwrap().render(&v, &mut Rng::new(7), &mut missing);
        (s, missing)
    }

    #[test]
    fn renders_variables_and_counts_missing() {
        assert_eq!(render("/a/{{ id }}/{{x}}", &[("id", "5"), ("x", "y")]), ("/a/5/y".into(), 0));
        assert_eq!(render("/a/{{ id }}", &[]), ("/a/".into(), 1));
    }

    #[test]
    fn helpers_work() {
        let (s, _) = render("{{ $randomNumber(3, 3) }}", &[]);
        assert_eq!(s, "3");
        let (s, _) = render("{{ $randomString(12) }}", &[]);
        assert_eq!(s.len(), 12);
        let (u, _) = render("{{ $uuid }}", &[]);
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        // the default length is 10
        assert_eq!(render("{{ $randomString() }}", &[]).0.len(), 10);
        // `$uuid` is stable within a virtual user when the engine stores it
        assert_eq!(render("{{ $uuid }}-{{ $uuid }}", &[("$uuid", "abc")]).0, "abc-abc");
    }

    #[test]
    fn rejects_bad_templates() {
        assert!(Template::parse("{{ nope").unwrap_err().contains("unterminated"));
        assert!(Template::parse("{{ }}").is_err());
        assert!(Template::parse("{{ $nosuch }}").unwrap_err().contains("unknown helper"));
        assert!(Template::parse("{{ $randomNumber(5, 1) }}").is_err());
        assert!(Template::parse("{{ $randomNumber(a, 1) }}").is_err());
        assert!(Template::parse("{{ $uuid(1) }}").is_err());
        assert!(Template::parse("{{ $timestamp }}").unwrap_err().contains("unknown helper"));
        assert!(Template::parse("{{ $randomString }}").is_err()); // needs parentheses
    }

    #[test]
    fn literal_detection() {
        assert!(Template::parse("plain").unwrap().is_literal());
        assert!(!Template::parse("a{{b}}").unwrap().is_literal());
    }
}
