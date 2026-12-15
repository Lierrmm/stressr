use serde_norway::Value;
use std::time::Duration;

/// Parse a duration for phases and think times: a bare YAML number is
/// seconds, and a string needs a unit (`500ms`, `30s`, `10min`, `2 hours`, `1d`, ...).
///
/// A unitless *string* like `"10"` is rejected: many tools read it as
/// 10 **milliseconds**, which is almost never what was meant.
pub(crate) fn parse_duration(v: &Value) -> Result<Duration, String> {
    let secs = match v {
        Value::Number(n) => n.as_f64().ok_or("not a number")?,
        Value::String(s) => parse_str(s)?,
        _ => return Err("expected a number of seconds or a string like \"30s\", \"10min\"".into()),
    };
    if !secs.is_finite() || secs < 0.0 {
        return Err("must be zero or positive".into());
    }
    Ok(Duration::from_secs_f64(secs))
}

fn parse_str(s: &str) -> Result<f64, String> {
    let t = s.trim();
    let split = t.find(|c: char| !(c.is_ascii_digit() || c == '.'));
    let Some(split) = split else {
        return Err(format!(
            "ambiguous duration \"{s}\": write a plain number for seconds (e.g. 10) or add a unit (\"10s\", \"10min\")"
        ));
    };
    let (num, unit) = t.split_at(split);
    let n: f64 = num.parse().map_err(|_| format!("invalid duration \"{s}\""))?;
    let mult = match unit.trim().to_ascii_lowercase().as_str() {
        "ms" | "msec" | "msecs" | "millisecond" | "milliseconds" => 0.001,
        "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
        "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
        "d" | "day" | "days" => 86_400.0,
        "w" | "week" | "weeks" => 604_800.0,
        _ => return Err(format!("invalid duration \"{s}\": unknown unit `{}` (use ms, s, min, h, d, w)", unit.trim())),
    };
    Ok(n * mult)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Result<f64, String> {
        parse_duration(&Value::String(s.to_string())).map(|d| d.as_secs_f64())
    }

    #[test]
    fn numbers_are_seconds_and_strings_need_units() {
        assert_eq!(parse_duration(&serde_norway::from_str("90").unwrap()).unwrap().as_secs(), 90);
        assert_eq!(parse_duration(&serde_norway::from_str("0.5").unwrap()).unwrap().as_millis(), 500);
        assert_eq!(d("500ms").unwrap(), 0.5);
        assert_eq!(d("30s").unwrap(), 30.0);
        assert_eq!(d("10min").unwrap(), 600.0);
        assert_eq!(d("5 mins").unwrap(), 300.0);
        assert_eq!(d("2 hours").unwrap(), 7200.0);
        assert_eq!(d("1.5h").unwrap(), 5400.0);
        assert_eq!(d("1d").unwrap(), 86_400.0);
        assert_eq!(d("1w").unwrap(), 604_800.0);
    }

    #[test]
    fn rejects_ambiguous_and_bad_values() {
        assert!(d("10").unwrap_err().contains("ambiguous"));
        assert!(d("soon").is_err());
        assert!(d("10 parsecs").unwrap_err().contains("unknown unit"));
        assert!(d("").is_err());
        assert!(parse_duration(&Value::Bool(true)).is_err());
        assert!(parse_duration(&serde_norway::from_str("-5").unwrap()).is_err());
    }
}
