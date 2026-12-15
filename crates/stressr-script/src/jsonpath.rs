//! A small JSONPath subset, enough for captures: `$`, `.key`, `['key']`, `[0]`,
//! and `[*]` / `.*` (which selects the first element). Recursive descent (`..`),
//! filters and slices are rejected at parse time.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
enum Seg {
    Key(String),
    Index(usize),
    First,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JsonPath(Vec<Seg>);

impl JsonPath {
    pub fn parse(s: &str) -> Result<JsonPath, String> {
        let Some(mut rest) = s.strip_prefix('$') else {
            return Err("JSONPath must start with `$`, e.g. `$.user.id`".into());
        };
        let mut segs = Vec::new();
        while !rest.is_empty() {
            if let Some(r) = rest.strip_prefix("..") {
                let _ = r;
                return Err(unsupported(rest));
            } else if let Some(r) = rest.strip_prefix('.') {
                let end = r.find(['.', '[']).unwrap_or(r.len());
                let key = &r[..end];
                if key.is_empty() {
                    return Err(format!("empty key in JSONPath `{s}`"));
                }
                segs.push(if key == "*" { Seg::First } else { Seg::Key(key.to_string()) });
                rest = &r[end..];
            } else if let Some(r) = rest.strip_prefix('[') {
                let Some(close) = r.find(']') else {
                    return Err(format!("missing `]` in JSONPath `{s}`"));
                };
                let inner = r[..close].trim();
                segs.push(if inner == "*" {
                    Seg::First
                } else if let Ok(i) = inner.parse::<usize>() {
                    Seg::Index(i)
                } else if let Some(k) = quoted(inner) {
                    Seg::Key(k.to_string())
                } else {
                    return Err(unsupported(&rest[..close + 2]));
                });
                rest = &r[close + 1..];
            } else {
                return Err(unsupported(rest));
            }
        }
        Ok(JsonPath(segs))
    }

    /// First value matching the path.
    pub fn eval<'a>(&self, root: &'a Value) -> Option<&'a Value> {
        let mut cur = root;
        for seg in &self.0 {
            cur = match (seg, cur) {
                (Seg::Key(k), Value::Object(m)) => m.get(k)?,
                (Seg::Index(i), Value::Array(a)) => a.get(*i)?,
                (Seg::First, Value::Array(a)) => a.first()?,
                (Seg::First, Value::Object(m)) => m.values().next()?,
                _ => return None,
            };
        }
        Some(cur)
    }
}

fn quoted(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    if b.len() >= 2 && (b[0] == b'\'' || b[0] == b'"') && b[b.len() - 1] == b[0] {
        Some(&s[1..s.len() - 1])
    } else {
        None
    }
}

fn unsupported(at: &str) -> String {
    format!("unsupported JSONPath syntax near `{at}` (supported: `$.a.b`, `$['a']`, `$.items[0]`, `[*]`)")
}

/// Render a captured JSON value as a string for use in templates.
pub fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn get(path: &str, v: Value) -> Option<String> {
        JsonPath::parse(path).unwrap().eval(&v).map(value_to_string)
    }

    #[test]
    fn evaluates_supported_syntax() {
        let v = json!({"items": [{"id": 42, "n": "a"}, {"id": 43}], "a-b": true, "user": {"name": "x"}});
        assert_eq!(get("$.items[0].id", v.clone()).as_deref(), Some("42"));
        assert_eq!(get("$.items[1].id", v.clone()).as_deref(), Some("43"));
        assert_eq!(get("$.items[*].n", v.clone()).as_deref(), Some("a"));
        assert_eq!(get("$['a-b']", v.clone()).as_deref(), Some("true"));
        assert_eq!(get("$.user.name", v.clone()).as_deref(), Some("x"));
        assert_eq!(get("$.items[5].id", v.clone()), None);
        assert_eq!(get("$.nope", v), None);
    }

    #[test]
    fn rejects_unsupported_syntax() {
        assert!(JsonPath::parse("id").unwrap_err().contains("must start with `$`"));
        assert!(JsonPath::parse("$..id").unwrap_err().contains("unsupported"));
        assert!(JsonPath::parse("$.a[?(@.b)]").unwrap_err().contains("unsupported"));
        assert!(JsonPath::parse("$.a[1:2]").unwrap_err().contains("unsupported"));
        assert!(JsonPath::parse("$.a[").is_err());
    }
}
