//! The time as text, without a window (`clock --print`): for a terminal,
//! and for the assistant, which runs it as a tool. The model cannot know
//! the date and time otherwise.

use std::time::Duration;

use crate::{Now, timer};

/// Prints the time now, or with `timer` what a timer of that length
/// would do; the exit code.
pub fn run(timer: Option<String>) -> i32 {
    let seconds = crate::unix_time();
    let now = Now::at(seconds);
    match timer {
        None => {
            println!("{}", now_text(&now));
            0
        }
        Some(length) => match timer::parse_duration(&length) {
            Ok(length) => {
                let ends = Now::at(seconds + length.as_secs() as i64);
                println!("{}", timer_text(length, &now, &ends));
                0
            }
            Err(why) => {
                eprintln!("clock: {why}");
                2
            }
        },
    }
}

/// "Friday, 4 December 2026, 17:05 (local time, CET)".
pub fn now_text(now: &Now) -> String {
    format!(
        "{}, {:02}:{:02} (local time, {})",
        now.date(),
        now.hour,
        now.minute,
        now.zone
    )
}

/// When a timer started now ends: "A timer for 5:00 (5 minutes) started
/// now ends at 17:10." With the day too when it ends on another. Whether
/// one runs is for the asker to say: the assistant's chat starts one with
/// the answer (the tool's `show`); a terminal does not.
pub fn timer_text(length: Duration, now: &Now, ends: &Now) -> String {
    let same_day = (now.year, now.month, now.day) == (ends.year, ends.month, ends.day);
    // Seconds only matter to short timers.
    let at = if length < Duration::from_secs(10 * 60) {
        format!("{:02}:{:02}:{:02}", ends.hour, ends.minute, ends.second)
    } else {
        format!("{:02}:{:02}", ends.hour, ends.minute)
    };
    format!(
        "A timer for {} ({}) started now ends {}at {at}.",
        timer::timer_text(length),
        length_words(length),
        if same_day {
            String::new()
        } else {
            format!("on {} ", ends.date())
        }
    )
}

/// A length in words: "1 hour 30 minutes", "90 seconds" is "1 minute
/// 30 seconds".
pub fn length_words(length: Duration) -> String {
    let seconds = length.as_secs();
    let parts = [
        (seconds / 3600, "hour"),
        (seconds / 60 % 60, "minute"),
        (seconds % 60, "second"),
    ];
    let words: Vec<String> = parts
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, unit)| format!("{count} {unit}{}", if *count == 1 { "" } else { "s" }))
        .collect();
    if words.is_empty() {
        "0 seconds".into()
    } else {
        words.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(weekday: usize, day: u32, hour: u32, minute: u32, second: u32) -> Now {
        Now {
            hour,
            minute,
            second,
            weekday,
            day,
            month: 11,
            year: 2026,
            zone: "CET".into(),
        }
    }

    #[test]
    fn the_time_is_said() {
        assert_eq!(
            now_text(&at(5, 4, 17, 5, 12)),
            "Friday, 4 December 2026, 17:05 (local time, CET)"
        );
    }

    #[test]
    fn a_timer_is_said() {
        let now = at(5, 4, 17, 5, 12);
        assert_eq!(
            timer_text(Duration::from_secs(300), &now, &at(5, 4, 17, 10, 12)),
            "A timer for 5:00 (5 minutes) started now ends at 17:10:12."
        );
        assert_eq!(
            timer_text(Duration::from_secs(5400), &now, &at(5, 4, 18, 35, 12)),
            "A timer for 1:30:00 (1 hour 30 minutes) started now ends at 18:35."
        );
        assert_eq!(
            timer_text(Duration::from_secs(8 * 3600), &now, &at(6, 5, 1, 5, 12)),
            "A timer for 8:00:00 (8 hours) started now ends on \
             Saturday, 5 December 2026 at 01:05."
        );
    }

    #[test]
    fn lengths_are_put_in_words() {
        assert_eq!(length_words(Duration::from_secs(90)), "1 minute 30 seconds");
        assert_eq!(length_words(Duration::from_secs(3601)), "1 hour 1 second");
        assert_eq!(length_words(Duration::from_secs(45)), "45 seconds");
    }
}
