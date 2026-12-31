//! `--since` values and local time, without a date library.

use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    TzSpecificLocalTimeToSystemTime,
};

/// From 1601, where Windows counts from, to 1970, in milliseconds.
const EPOCH_MS: u64 = 11_644_473_600_000;

/// `7d`, `24h`, or a local date `2026-12-31` (from its start), as milliseconds since 1970.
pub fn since(value: &str, now: u64) -> Result<u64, String> {
    let bad = || "--since needs something like 7d, 24h or 2026-12-31.".to_string();
    for (suffix, unit) in [('d', 86_400_000u64), ('h', 3_600_000)] {
        if let Some(n) = value.strip_suffix(suffix) {
            let n: u64 = n.parse().map_err(|_| bad())?;
            return Ok(now.saturating_sub(n.saturating_mul(unit)));
        }
    }
    let mut parts = value.split('-');
    let mut next = |len: usize| {
        parts
            .next()
            .filter(|p| p.len() == len && p.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|p| p.parse::<u16>().ok())
            .ok_or_else(bad)
    };
    let local = SYSTEMTIME {
        wYear: next(4)?,
        wMonth: next(2)?,
        wDay: next(2)?,
        wDayOfWeek: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    if parts.next().is_some() {
        return Err(bad());
    }
    // SAFETY: plain structures in and out. Impossible dates are refused.
    let utc = unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        (TzSpecificLocalTimeToSystemTime(std::ptr::null(), &local, &mut utc) != 0).then_some(utc)
    };
    utc.and_then(|t| millis(&t)).ok_or_else(bad)
}

fn millis(t: &SYSTEMTIME) -> Option<u64> {
    let mut f = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: plain structures in and out.
    if unsafe { SystemTimeToFileTime(t, &mut f) } == 0 {
        return None;
    }
    let ticks = u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
    (ticks / 10_000).checked_sub(EPOCH_MS)
}

/// Local time with its offset, `2026-12-31T14:05:09+06:00`.
pub fn iso(ms: u64) -> String {
    let ticks = ms.saturating_add(EPOCH_MS).saturating_mul(10_000);
    let f = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: plain structures in and out; all zero if the time is out of range.
    let local = unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        FileTimeToSystemTime(&f, &mut utc);
        SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local);
        local
    };
    // How far the local clock is from UTC at that moment, summer time included.
    let offset = millis(&local).map_or(0, |l| (l as i64 - (ms - ms % 1000) as i64) / 60_000)
        - i64::from(local.wMilliseconds) / 60_000;
    let sign = if offset < 0 { '-' } else { '+' };
    let offset = offset.abs();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        local.wYear,
        local.wMonth,
        local.wDay,
        local.wHour,
        local.wMinute,
        local.wSecond,
        offset / 60,
        offset % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn since_and_iso_agree_on_local_time() {
        assert_eq!(since("2d", 200_000_000), Ok(200_000_000 - 172_800_000));
        assert_eq!(since("9999999999h", 5), Ok(0));
        let midnight = since("2026-12-31", 0).expect("date");
        assert!(
            iso(midnight).starts_with("2026-12-31T00:00:00"),
            "{}",
            iso(midnight)
        );
        assert!(iso(midnight + 3_723_500).starts_with("2026-12-31T01:02:03"));
        for bad in [
            "",
            "d",
            "2026-13-01",
            "2026-02-30",
            "26-1-1",
            "2026-12-31-1",
            "-1d",
        ] {
            assert!(since(bad, 0).is_err(), "{bad}");
        }
    }
}
