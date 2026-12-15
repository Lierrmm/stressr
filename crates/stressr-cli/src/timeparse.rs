//! Parsing for `--shard` and `--start-at`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};
use stressr_engine::result::ShardInfo;

/// `k/N` with 1 <= k <= N, e.g. `2/4`.
pub fn parse_shard(s: &str) -> Result<ShardInfo, String> {
    let bad = || format!("invalid shard `{s}`: expected `k/N` with 1 <= k <= N, e.g. 2/4");
    let (k, n) = s.split_once('/').ok_or_else(bad)?;
    let (index, count): (u32, u32) = (k.trim().parse().map_err(|_| bad())?, n.trim().parse().map_err(|_| bad())?);
    if count == 0 || index == 0 || index > count {
        return Err(bad());
    }
    Ok(ShardInfo { index, count })
}

/// Unix epoch seconds (`1767225600` or `1767225600.5`) or UTC ISO 8601
/// (`2026-12-11T14:30:00Z`, optional fractional seconds).
pub fn parse_start_at(s: &str) -> Result<SystemTime, String> {
    let s = s.trim();
    if let Ok(secs) = s.parse::<f64>() {
        if !secs.is_finite() || secs < 0.0 {
            return Err(format!("invalid start time `{s}`"));
        }
        return Ok(UNIX_EPOCH + Duration::from_secs_f64(secs));
    }
    let bad = || format!("invalid start time `{s}`: use unix epoch seconds or UTC like 2026-12-11T14:30:00Z");
    let body = s.strip_suffix('Z').or_else(|| s.strip_suffix('z')).ok_or_else(bad)?;
    let (date, time) = body.split_once(['T', 't']).ok_or_else(bad)?;
    let d: Vec<&str> = date.split('-').collect();
    let t: Vec<&str> = time.split(':').collect();
    if d.len() != 3 || t.len() != 3 {
        return Err(bad());
    }
    let num = |x: &str| x.parse::<i64>().map_err(|_| bad());
    let (y, mo, da) = (num(d[0])?, num(d[1])?, num(d[2])?);
    let (h, mi) = (num(t[0])?, num(t[1])?);
    let sec: f64 = t[2].parse().map_err(|_| bad())?;
    if !(1..=12).contains(&mo)
        || !(1..=31).contains(&da)
        || !(0..24).contains(&h)
        || !(0..60).contains(&mi)
        || !(0.0..61.0).contains(&sec)
    {
        return Err(bad());
    }
    let days = days_from_civil(y, mo, da);
    let secs = days as f64 * 86400.0 + (h * 3600 + mi * 60) as f64 + sec;
    if secs < 0.0 {
        return Err(bad());
    }
    Ok(UNIX_EPOCH + Duration::from_secs_f64(secs))
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(t: SystemTime) -> f64 {
        t.duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
    }

    #[test]
    fn shards() {
        assert_eq!(parse_shard("2/4").unwrap(), ShardInfo { index: 2, count: 4 });
        assert_eq!(parse_shard(" 1 / 1 ").unwrap(), ShardInfo { index: 1, count: 1 });
        for bad in ["0/4", "5/4", "1/0", "x/4", "3", "1/2/3", ""] {
            assert!(parse_shard(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn epoch_and_iso() {
        assert_eq!(secs(parse_start_at("1767225600").unwrap()), 1_767_225_600.0);
        assert_eq!(secs(parse_start_at("1767225600.5").unwrap()), 1_767_225_600.5);
        assert_eq!(secs(parse_start_at("1970-01-01T00:00:00Z").unwrap()), 0.0);
        assert_eq!(secs(parse_start_at("2026-01-01T00:00:00Z").unwrap()), 1_767_225_600.0);
        assert_eq!(secs(parse_start_at("2024-02-29T12:00:00.5Z").unwrap()), 1_709_208_000.5);
        assert_eq!(secs(parse_start_at("2026-12-11T14:30:00Z").unwrap()), 1_796_999_400.0);
    }

    #[test]
    fn rejects_bad_times() {
        for bad in [
            "",
            "tomorrow",
            "2026-12-11 14:30:00Z",
            "2026-13-01T00:00:00Z",
            "2026-12-11T25:00:00Z",
            "2026-12-11T14:30:00+02:00",
            "-5",
        ] {
            assert!(parse_start_at(bad).is_err(), "{bad}");
        }
    }
}
