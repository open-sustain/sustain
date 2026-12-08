// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gtk::glib;

/// Render a `SystemTime` as `dd/mm/YYYY HH:MM`.
///
/// Returns `None` when the timestamp is before the Unix epoch, which only
/// happens for pathological clocks; callers decide how to render that (em
/// dash in a details panel, empty cell in the table).
pub(crate) fn format_system_time_short(time: SystemTime) -> Option<String> {
    let since_epoch = time.duration_since(UNIX_EPOCH).ok()?;
    let seconds = i64::try_from(since_epoch.as_secs()).ok()?;
    let local = glib::DateTime::from_unix_local(seconds).ok()?;
    local
        .format("%d/%m/%Y %H:%M")
        .ok()
        .map(|text| text.to_string())
}

/// Read a date typed the way [`format_system_time_short`] writes one,
/// `dd/mm/YYYY HH:MM` in local time. The time may be left out, for the
/// start of that day.
///
/// Returns `None` for any other text, for a date that does not exist, and
/// for one before 1970, which the library does not hold.
pub(crate) fn parse_system_time_short(text: &str) -> Option<SystemTime> {
    let mut parts = text.split_whitespace();
    let [day, month, year] = whole_numbers(parts.next()?, '/')?;
    let [hour, minute] = match parts.next() {
        Some(time) => whole_numbers(time, ':')?,
        None => [0, 0],
    };
    if parts.next().is_some() {
        return None;
    }
    let local = glib::DateTime::from_local(year, month, day, hour, minute, 0.0).ok()?;
    let seconds = u64::try_from(local.to_unix()).ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(seconds))
}

/// The `N` whole numbers `text` holds, `separator` between them.
fn whole_numbers<const N: usize>(text: &str, separator: char) -> Option<[i32; N]> {
    let mut numbers = [0; N];
    let mut parts = text.split(separator);
    for number in &mut numbers {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

#[cfg(test)]
mod tests {
    use super::{format_system_time_short, parse_system_time_short};
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn a_date_is_read_back_as_it_is_written() {
        // Noon UTC in mid-January: on the minute, and far from any change
        // of local offset.
        let time = UNIX_EPOCH + Duration::from_secs(1_579_089_600);
        let written = format_system_time_short(time).expect("formats local timestamp");

        assert_eq!(parse_system_time_short(&written), Some(time));
        assert_eq!(
            parse_system_time_short(&format!("  {written} ")),
            Some(time)
        );
    }

    #[test]
    fn a_date_typed_without_a_time_is_the_start_of_its_day() {
        let midnight = parse_system_time_short("12/04/2005 00:00");

        assert!(midnight.is_some());
        assert_eq!(parse_system_time_short("12/04/2005"), midnight);
        assert_eq!(parse_system_time_short("12/4/2005 0:00"), midnight);
    }

    #[test]
    fn text_that_is_no_date_the_library_holds_is_refused() {
        for text in [
            "",
            "yesterday",
            "2005-04-12",
            "31/02/2005",
            "12/13/2005",
            "12/04/2005 24:00",
            "12/04/2005 18:30 extra",
            "12/04/2005 18",
            "12/04",
            "12/04/1960",
            // Year 5, not 2005.
            "12/04/05",
            "+1/04/2005",
        ] {
            assert_eq!(parse_system_time_short(text), None, "{text:?}");
        }
    }

    #[test]
    fn format_system_time_short_renders_local_time_in_dmy_hm() {
        let time = UNIX_EPOCH + Duration::from_secs(1_577_882_700);
        let rendered = format_system_time_short(time).expect("formats local timestamp");

        assert_eq!(rendered.len(), "01/01/2020 12:45".len());
        assert_eq!(&rendered[2..3], "/");
        assert_eq!(&rendered[5..6], "/");
        assert_eq!(&rendered[10..11], " ");
        assert_eq!(&rendered[13..14], ":");
    }
}
