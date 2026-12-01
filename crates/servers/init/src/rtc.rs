//! Reads the date and time from the CMOS real-time clock.
//!
//! The kernel keeps time in ticks since it started and knows nothing of
//! dates; init reads the hardware's clock once, here, and tells it
//! ([`jarvis_user::clock_set`]).

use jarvis_user::{CapId, port_in, port_out};

const INDEX: u16 = 0x70;
const DATA: u16 = 0x71;
/// The ports of the clock: its index and its data register.
pub const PORTS: (u16, u16) = (INDEX, 2);

fn read(ports: CapId, register: u8) -> u8 {
    // Bit 7 of the index is clear, which keeps non-maskable interrupts
    // enabled.
    let _ = port_out(ports, INDEX, 1, register as u32);
    port_in(ports, DATA, 1).unwrap_or(0xff) as u8
}

fn updating(ports: CapId) -> bool {
    read(ports, 0x0a) & 0x80 != 0
}

/// Waits out an update in progress; gives up on a clock that never ends
/// one (or is not there: it then reads as all ones).
fn settle(ports: CapId) -> Option<()> {
    (0..100_000).any(|_| !updating(ports)).then_some(())
}

/// Seconds, minutes, hours, day, month, year (two digits).
fn snapshot(ports: CapId) -> [u8; 6] {
    [0x00, 0x02, 0x04, 0x07, 0x08, 0x09].map(|register| read(ports, register))
}

/// Days from 1970-01-01 to the given date (proleptic Gregorian).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Unix time now, if the clock reads as a valid date (taken as UTC, in
/// 2000-2099). `ports` must cover [`PORTS`].
pub fn now(ports: CapId) -> Option<u64> {
    // Read until two reads agree outside an update, so no field is torn.
    let mut tries = 0;
    let raw = loop {
        settle(ports)?;
        let first = snapshot(ports);
        settle(ports)?;
        if snapshot(ports) == first {
            break first;
        }
        tries += 1;
        if tries > 8 {
            return None;
        }
    };
    let status = read(ports, 0x0b);
    let binary = status & 0x04 != 0;
    let decode = |value: u8| {
        if binary {
            value
        } else {
            (value & 0x0f) + (value >> 4) * 10
        }
    };
    let [second, minute, hour_raw, day, month, year] = raw;
    let pm = hour_raw & 0x80 != 0;
    let mut hour = decode(hour_raw & 0x7f);
    if status & 0x02 == 0 {
        // 12-hour clock.
        hour %= 12;
        if pm {
            hour += 12;
        }
    }
    let (second, minute, day, month) = (decode(second), decode(minute), decode(day), decode(month));
    let year = 2000 + decode(year) as i64;
    if second > 59
        || minute > 59
        || hour > 23
        || !(1..=31).contains(&day)
        || !(1..=12).contains(&month)
    {
        return None;
    }
    let days = days_from_civil(year, month as i64, day as i64);
    let seconds = days * 86_400 + hour as i64 * 3600 + minute as i64 * 60 + second as i64;
    u64::try_from(seconds).ok()
}
