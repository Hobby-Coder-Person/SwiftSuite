//! FILETIME (100 ns since 1601) and the ISO dates Graph uses.
const EPOCH: i64 = 116_444_736_000_000_000;

pub fn now() -> i64 {
    EPOCH + (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() / 100) as i64
}

pub fn to_iso(ft: i64) -> String {
    let t = (ft - EPOCH).max(0);
    let (secs, frac) = (t / 10_000_000, t % 10_000_000);
    let (days, s) = (secs / 86400, secs % 86400);
    let z = days + 719468;
    let era = z / 146097;
    let doe = z % 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", s / 3600, s / 60 % 60, s % 60, frac / 10_000)
}

pub fn from_iso(s: &str) -> Option<i64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let secs = n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?;
    let digits: String =
        s.get(19..)?.trim_start_matches('.').chars().take_while(|c| c.is_ascii_digit()).take(7).collect();
    let frac = format!("{digits:0<7}").parse::<i64>().ok()?;
    let y = y - (m <= 2) as i64;
    let era = y / 400;
    let yoe = y % 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
    Some(EPOCH + (days * 86400 + secs) * 10_000_000 + frac)
}

/// Graph keeps milliseconds; compare local times at that precision.
pub fn same(a: i64, b: i64) -> bool {
    a / 10_000 == b / 10_000
}

#[test]
fn round_trip() {
    for s in ["2026-12-28T03:04:05.678Z", "2000-02-29T23:59:59.000Z", "1999-03-01T00:00:00.120Z"] {
        assert_eq!(to_iso(from_iso(s).unwrap()), s);
    }
    assert_eq!(from_iso("1970-01-01T00:00:00Z"), Some(EPOCH));
    assert_eq!(from_iso("2020-01-01T00:00:00.5Z").unwrap() - from_iso("2020-01-01T00:00:00Z").unwrap(), 5_000_000);
}
