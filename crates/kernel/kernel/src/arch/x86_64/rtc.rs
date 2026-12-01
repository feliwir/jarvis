//! Reads the date and time from the CMOS real-time clock once, at boot.
//! Afterwards the clock belongs to whichever driver init hands its ports to.

use super::port;

const INDEX: u16 = 0x70;
const DATA: u16 = 0x71;

fn read(register: u8) -> u8 {
    // SAFETY: the CMOS ports are not handed to anyone before the system
    // starts; bit 7 of the index keeps non-maskable interrupts enabled.
    unsafe {
        port::outb(INDEX, register);
        port::inb(DATA)
    }
}

fn updating() -> bool {
    read(0x0a) & 0x80 != 0
}

/// Seconds, minutes, hours, day, month, year (two digits).
fn snapshot() -> [u8; 6] {
    [
        read(0x00),
        read(0x02),
        read(0x04),
        read(0x07),
        read(0x08),
        read(0x09),
    ]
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
/// 2000-2099).
pub fn now() -> Option<u64> {
    // Read until two reads agree outside an update, so no field is torn.
    let mut tries = 0;
    let raw = loop {
        while updating() {
            core::hint::spin_loop();
        }
        let first = snapshot();
        while updating() {
            core::hint::spin_loop();
        }
        if snapshot() == first {
            break first;
        }
        tries += 1;
        if tries > 8 {
            return None;
        }
    };
    let status = read(0x0b);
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
