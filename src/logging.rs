//! Timestamps for the server log (see the `log!` macro).

use std::time::{SystemTime, UNIX_EPOCH};

/// The current local time, e.g. `2026-12-22 18:40:12.345` (in UTC with a `Z`
/// suffix when the local time is unknown).
pub fn timestamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let millis = now.subsec_millis();
    match local_seconds(now.as_secs()) {
        Some(local) => format!("{local}.{millis:03}"),
        None => format!("{}.{millis:03}Z", utc_seconds(now.as_secs())),
    }
}

/// `YYYY-MM-DD HH:MM:SS` of `secs` since the epoch in local time.
#[cfg(target_os = "macos")]
fn local_seconds(secs: u64) -> Option<String> {
    let t = secs as libc::time_t;
    // SAFETY: localtime_r only writes the `tm` it is given.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return None;
    }
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    ))
}

#[cfg(not(target_os = "macos"))]
fn local_seconds(_secs: u64) -> Option<String> {
    None
}

/// `YYYY-MM-DD HH:MM:SS` of `secs` since the epoch in UTC.
fn utc_seconds(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_dates() {
        assert_eq!(utc_seconds(0), "1970-01-01 00:00:00");
        assert_eq!(utc_seconds(1_797_813_859), "2026-12-21 00:44:19");
        assert_eq!(utc_seconds(951_782_400), "2000-02-29 00:00:00");
    }

    #[test]
    fn timestamp_shape() {
        let t = timestamp();
        // `YYYY-MM-DD HH:MM:SS.mmm`, plus `Z` only when local time is unknown.
        assert!(t.len() >= 23, "{t}");
        assert_eq!(&t[4..5], "-");
        assert_eq!(&t[10..11], " ");
    }
}
