//! The date, for the log and for S3.

use std::time::{SystemTime, UNIX_EPOCH};

/// The time as S3 has it, `20130524T000000Z`.
pub fn date() -> String {
    written(now(), "", "")
}

/// The time as people read it, `2013-05-24T00:00:00Z`.
pub fn time() -> String {
    written(now(), "-", ":")
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

/// Seconds since 1970 as a date, with these between the parts of the day and of the time.
fn written(since: u64, dash: &str, colon: &str) -> String {
    let (days, seconds) = (since / 86400, since % 86400);
    // Years that begin in March end with the day that not all have.
    let shifted = days + 719_468;
    let (era, day) = (shifted / 146_097, shifted % 146_097);
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    format!(
        "{year:04}{dash}{month:02}{dash}{day:02}T{hour:02}{colon}{minute:02}{colon}{second:02}Z"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_written_as_dates() {
        for (since, expected) in [
            (0, "19700101T000000Z"),
            (951_782_400, "20000229T000000Z"),
            (1_369_353_600, "20130524T000000Z"),
            (1_798_761_599, "20261231T235959Z"),
            (4_107_542_400, "21000301T000000Z"),
        ] {
            assert_eq!(written(since, "", ""), expected);
        }
        assert_eq!(written(1_798_761_599, "-", ":"), "2026-12-31T23:59:59Z");
    }
}
