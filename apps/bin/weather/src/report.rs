//! The weather as text, without a window (`weather --report`): for a
//! terminal, and for the assistant, which runs it as a tool.

use crate::api::{self, Forecast, Place};
use crate::{clock, compass, day_name, sky};

/// Fetches and prints the weather for `place` (found by name), or for
/// the remembered place; the exit code.
pub fn run(place: Option<String>, remembered: Option<Place>, fahrenheit: bool) -> i32 {
    let place = match place.filter(|p| !p.trim().is_empty()) {
        Some(name) => match api::search(name.trim()) {
            Ok(places) => match places.into_iter().next() {
                Some(place) => place,
                None => {
                    eprintln!("weather: no place called \"{}\" was found", name.trim());
                    return 1;
                }
            },
            Err(problem) => {
                eprintln!("weather: could not look up \"{}\": {problem}", name.trim());
                return 1;
            }
        },
        None => match remembered {
            Some(place) => place,
            None => {
                eprintln!("weather: say which place, with --place=PLACE");
                return 2;
            }
        },
    };
    match api::forecast(&place) {
        Ok(forecast) => {
            print!("{}", text(&place, &forecast, fahrenheit));
            0
        }
        Err(problem) => {
            eprintln!("weather: could not get the forecast: {problem}");
            1
        }
    }
}

/// The report: the weather now, every third hour of the next day, and
/// the coming days.
pub fn text(place: &Place, forecast: &Forecast, fahrenheit: bool) -> String {
    // Rounded, and never "-0".
    let degrees = |celsius: f64| {
        if fahrenheit {
            format!("{:.0} °F", (celsius * 9.0 / 5.0 + 32.0).round() + 0.0)
        } else {
            format!("{:.0} °C", celsius.round() + 0.0)
        }
    };
    let wind = |km_h: f64| {
        if fahrenheit {
            format!("{:.0} mph", km_h * 0.621_371)
        } else {
            format!("{km_h:.0} km/h")
        }
    };
    let condition = |code: u8| sky::describe(code).1.to_lowercase();
    // Said only when there is a chance: a line per hour and day adds up.
    let chance = |chance: Option<f64>| match chance {
        Some(c) if c.round() > 0.0 => format!(", {c:.0}% chance of rain or snow"),
        _ => String::new(),
    };

    let now = &forecast.current;
    let whereabouts = place.whereabouts();
    let mut out = format!(
        "Weather in {}{} (from Open-Meteo), local time {}:\n",
        place.name,
        if whereabouts.is_empty() {
            String::new()
        } else {
            format!(", {whereabouts}")
        },
        now.time.replace('T', " ")
    );
    out.push_str(&format!(
        "Now: {}, {} (feels like {}), humidity {:.0}%, wind {} from the {}, {}.\n",
        condition(now.code),
        degrees(now.temperature),
        degrees(now.feels_like),
        now.humidity,
        wind(now.wind_speed),
        compass(now.wind_direction),
        if now.precipitation > 0.0 {
            format!(
                "{:.1} mm of rain or snow in the last hour",
                now.precipitation
            )
        } else {
            "no rain or snow".into()
        }
    ));
    out.push_str("Next hours:\n");
    for hour in forecast.hours.iter().step_by(3) {
        out.push_str(&format!(
            "- {}: {}, {}{}\n",
            clock(&hour.time),
            degrees(hour.temperature),
            condition(hour.code),
            chance(hour.precipitation_chance)
        ));
    }
    out.push_str("Coming days:\n");
    for (index, day) in forecast.days.iter().enumerate() {
        out.push_str(&format!(
            "- {} ({}): {}, {} to {}{}{}, sunrise {}, sunset {}\n",
            day_name(&day.date, index),
            day.date,
            condition(day.code),
            degrees(day.low),
            degrees(day.high),
            if day.precipitation > 0.0 {
                format!(", {:.1} mm of rain or snow", day.precipitation)
            } else {
                String::new()
            },
            chance(day.precipitation_chance),
            clock(&day.sunrise),
            clock(&day.sunset)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tests::{FORECAST_JSON, SEARCH_JSON};

    #[test]
    fn the_report_says_it_all() {
        let place = api::parse_search(SEARCH_JSON, "Paris").unwrap().remove(0);
        let forecast = api::parse_forecast(FORECAST_JSON).unwrap();
        let text = text(&place, &forecast, false);
        assert!(text.starts_with("Weather in Paris, Île-de-France Region, France"));
        assert!(text.contains("local time 2026-12-04 15:45"));
        assert!(text.contains("Now: overcast, 1 °C (feels like -2 °C), humidity 90%"));
        assert_eq!(text.lines().filter(|l| l.contains(":00: ")).count(), 8);
        assert!(text.contains("- Today (2026-12-04): light drizzle, "));
        assert_eq!(text.lines().filter(|l| l.contains("sunrise")).count(), 7);
        assert!(text.ends_with('\n'));
        assert!(super::text(&place, &forecast, true).contains("Now: overcast, 34 °F"));
    }
}
