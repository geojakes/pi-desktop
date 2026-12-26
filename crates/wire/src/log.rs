//! Lines in the logs of the app and of pi-host. Each begins with the time,
//! so that a reader can tell what belongs together.

use std::fmt::Display;
use std::time::{SystemTime, UNIX_EPOCH};

/// The length of what `now` returns.
pub const TIME: usize = 21;

/// Writes one line to the log, which is where stderr goes. Takes what
/// `format!` does.
#[macro_export]
macro_rules! log {
    ($($text:tt)*) => { $crate::log::line(format_args!($($text)*)) };
}

pub fn line(text: impl Display) {
    // In one piece: several threads and programs write to the same file.
    let line = format!("{}{text}\n", String::from_utf8_lossy(&now()));
    eprint!("{line}");
}

/// Like "2026-12-26T04:01:59Z ". Does not allocate, so that the handler of
/// a crash can use it.
pub fn now() -> [u8; TIME] {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    time(since.map_or(0, |s| s.as_secs()))
}

fn time(seconds: u64) -> [u8; TIME] {
    // https://howardhinnant.github.io/date_algorithms.html#civil_from_days
    let days = seconds / 86_400 + 719_468;
    let (era, day_of_era) = (days / 146_097, days % 146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * from_march + 2) / 5 + 1;
    let month = if from_march < 10 {
        from_march + 3
    } else {
        from_march - 9
    };
    let year = era * 400 + year_of_era + u64::from(month <= 2);

    let mut text = *b"0000-00-00T00:00:00Z ";
    let fields = [
        (4, year),
        (7, month),
        (10, day),
        (13, seconds / 3_600 % 24),
        (16, seconds / 60 % 60),
        (19, seconds % 60),
    ];
    for (end, mut number) in fields {
        for digit in text[..end].iter_mut().rev() {
            if !digit.is_ascii_digit() {
                break;
            }
            *digit = b'0' + (number % 10) as u8;
            number /= 10;
        }
    }
    text
}

/// A line of the log without its time, if it has one.
pub fn without_time(line: &str) -> Option<&str> {
    let (time, text) = line.split_at_checked(TIME)?;
    let like = b"0000-00-00T00:00:00Z ";
    let fits = |(c, like): (u8, &u8)| match like {
        b'0' => c.is_ascii_digit(),
        _ => c == *like,
    };
    time.bytes().zip(like).all(fits).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_begins_with_the_time() {
        let at = |seconds| String::from_utf8(time(seconds).to_vec()).unwrap();
        assert_eq!(at(0), "1970-01-01T00:00:00Z ");
        assert_eq!(at(951_782_399), "2000-02-28T23:59:59Z ");
        assert_eq!(at(951_782_400), "2000-02-29T00:00:00Z ");
        assert_eq!(at(1_798_257_719), "2026-12-26T04:01:59Z ");
        assert_eq!(at(1_798_761_599), "2026-12-31T23:59:59Z ");
        assert_eq!(without_time(&(at(0) + "text")), Some("text"));
        assert_eq!(without_time("pi-host: a line of an earlier build"), None);
        assert_eq!(without_time("short"), None);
    }
}
