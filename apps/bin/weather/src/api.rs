//! Open-Meteo (open-meteo.com): finding places by name, and their
//! forecast. Both are plain HTTPS requests answered with JSON, without an
//! account or key; only the place's name, or its coordinates, go out.

use std::time::Duration;

use serde::{Deserialize, Serialize};

const SEARCH: &str = "https://geocoding-api.open-meteo.com/v1/search";
const FORECAST: &str = "https://api.open-meteo.com/v1/forecast";
/// How long a request may take, all told.
const TIMEOUT: Duration = Duration::from_secs(20);
/// Most places a search lists.
const MATCHES: usize = 5;

/// A place, as a search finds it and as it is remembered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub name: String,
    /// Its state, region or province, if known.
    #[serde(default, alias = "admin1")]
    pub region: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    pub latitude: f64,
    pub longitude: f64,
}

impl Place {
    /// "Texas, United States": where the place is, after its name.
    pub fn whereabouts(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if let Some(region) = self.region.as_deref().filter(|r| *r != self.name) {
            parts.push(region);
        }
        if let Some(country) = &self.country {
            parts.push(country);
        }
        parts.join(", ")
    }
}

/// What can go wrong asking Open-Meteo, as the window says it.
#[derive(Clone, Debug, PartialEq)]
pub enum Problem {
    /// No network, or Open-Meteo's servers cannot be reached.
    Offline,
    /// No answer in time.
    Slow,
    /// An answer, but an error: its HTTP status.
    Status(u16),
    /// An answer that is not the JSON expected.
    Garbled(String),
    /// Anything else (TLS, say).
    Other(String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::Offline => {
                write!(f, "Open-Meteo cannot be reached. Is the network connected?")
            }
            Problem::Slow => write!(f, "Open-Meteo did not answer in time."),
            Problem::Status(code) => write!(f, "Open-Meteo answered with error {code}."),
            Problem::Garbled(why) => write!(f, "Open-Meteo's answer could not be read: {why}"),
            Problem::Other(why) => write!(f, "The weather could not be fetched: {why}"),
        }
    }
}

impl From<ureq::Error> for Problem {
    fn from(error: ureq::Error) -> Self {
        match error {
            ureq::Error::StatusCode(code) => Problem::Status(code),
            ureq::Error::Timeout(_) => Problem::Slow,
            ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Io(_) => {
                Problem::Offline
            }
            other => Problem::Other(other.to_string()),
        }
    }
}

/// `text` for a URL's query: unreserved characters as they are, every
/// other byte of its UTF-8 as `%XX`.
pub fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The search for places called `name`. "Paris, Texas" searches for
/// Paris; [`search`] prefers the matches whose region or country fits the
/// rest.
pub fn search_url(name: &str) -> String {
    let name = name.split(',').next().unwrap_or("").trim();
    format!(
        "{SEARCH}?name={}&count={}&language=en&format=json",
        encode(name),
        MATCHES * 2
    )
}

/// The forecast for a point: now, every hour and every day for a week, in
/// the place's own time zone, in °C and km/h.
pub fn forecast_url(latitude: f64, longitude: f64) -> String {
    format!(
        "{FORECAST}?latitude={latitude:.4}&longitude={longitude:.4}\
         &current=temperature_2m,apparent_temperature,relative_humidity_2m,precipitation,\
         weather_code,wind_speed_10m,wind_direction_10m,is_day\
         &hourly=temperature_2m,weather_code,precipitation_probability,is_day\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_sum,\
         precipitation_probability_max,sunrise,sunset\
         &timezone=auto&forecast_days=7"
    )
}

/// Reads a search's answer; `asked` is what was typed, to put the matches
/// that fit it ("Paris, Texas") first.
pub fn parse_search(json: &str, asked: &str) -> Result<Vec<Place>, Problem> {
    #[derive(Deserialize)]
    struct Answer {
        #[serde(default)]
        results: Vec<Place>,
    }
    let answer: Answer = serde_json::from_str(json).map_err(|e| Problem::Garbled(e.to_string()))?;
    let hints: Vec<String> = asked
        .split(',')
        .skip(1)
        .map(|hint| hint.trim().to_lowercase())
        .filter(|hint| !hint.is_empty())
        .collect();
    let fits = |place: &Place| {
        hints
            .iter()
            .filter(|hint| {
                [&place.region, &place.country]
                    .into_iter()
                    .flatten()
                    .any(|part| part.to_lowercase().starts_with(hint.as_str()))
            })
            .count()
    };
    let mut places = answer.results;
    // Stable: Open-Meteo's own order (by population) among equals.
    places.sort_by_key(|place| std::cmp::Reverse(fits(place)));
    places.truncate(MATCHES);
    Ok(places)
}

/// The weather now.
#[derive(Clone, Debug, PartialEq)]
pub struct Current {
    /// Local time, `2026-12-04T15:45`.
    pub time: String,
    pub temperature: f64,
    pub feels_like: f64,
    pub humidity: f64,
    pub precipitation: f64,
    pub code: u8,
    pub wind_speed: f64,
    /// Where the wind comes from, in degrees (0 north, 90 east).
    pub wind_direction: f64,
    pub day: bool,
}

/// One hour of the forecast.
#[derive(Clone, Debug, PartialEq)]
pub struct Hour {
    /// Local time, `2026-12-04T16:00`.
    pub time: String,
    pub temperature: f64,
    pub code: u8,
    /// Chance of rain or snow, in percent.
    pub precipitation_chance: Option<f64>,
    pub day: bool,
}

/// One day of the forecast.
#[derive(Clone, Debug, PartialEq)]
pub struct Day {
    /// `2026-12-04`.
    pub date: String,
    pub code: u8,
    pub high: f64,
    pub low: f64,
    /// Rain and snow, in mm.
    pub precipitation: f64,
    pub precipitation_chance: Option<f64>,
    /// Local times, `2026-12-04T08:02`.
    pub sunrise: String,
    pub sunset: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Forecast {
    pub current: Current,
    /// From the current hour on, for a day.
    pub hours: Vec<Hour>,
    pub days: Vec<Day>,
}

/// Reads a forecast's answer.
pub fn parse_forecast(json: &str) -> Result<Forecast, Problem> {
    #[derive(Deserialize)]
    struct Answer {
        current: RawCurrent,
        hourly: RawHourly,
        daily: RawDaily,
    }
    #[derive(Deserialize)]
    struct RawCurrent {
        time: String,
        temperature_2m: f64,
        apparent_temperature: f64,
        relative_humidity_2m: f64,
        precipitation: f64,
        weather_code: u8,
        wind_speed_10m: f64,
        wind_direction_10m: f64,
        is_day: u8,
    }
    // Open-Meteo gives null where it has no value.
    #[derive(Deserialize)]
    struct RawHourly {
        time: Vec<String>,
        temperature_2m: Vec<Option<f64>>,
        weather_code: Vec<Option<u8>>,
        precipitation_probability: Vec<Option<f64>>,
        is_day: Vec<Option<u8>>,
    }
    #[derive(Deserialize)]
    struct RawDaily {
        time: Vec<String>,
        weather_code: Vec<Option<u8>>,
        temperature_2m_max: Vec<Option<f64>>,
        temperature_2m_min: Vec<Option<f64>>,
        precipitation_sum: Vec<Option<f64>>,
        precipitation_probability_max: Vec<Option<f64>>,
        sunrise: Vec<String>,
        sunset: Vec<String>,
    }
    let answer: Answer = serde_json::from_str(json).map_err(|e| Problem::Garbled(e.to_string()))?;
    let c = answer.current;
    let current = Current {
        time: c.time,
        temperature: c.temperature_2m,
        feels_like: c.apparent_temperature,
        humidity: c.relative_humidity_2m,
        precipitation: c.precipitation,
        code: c.weather_code,
        wind_speed: c.wind_speed_10m,
        wind_direction: c.wind_direction_10m,
        day: c.is_day != 0,
    };
    // The hours from the current one on ("15:45" is in the 15:00 hour);
    // the times are local and sort as text.
    let this_hour = format!("{}:00", current.time.get(..13).unwrap_or(&current.time));
    let h = answer.hourly;
    let hours = (0..h.time.len())
        .filter(|&i| h.time[i] >= this_hour)
        .filter_map(|i| {
            Some(Hour {
                time: h.time[i].clone(),
                temperature: (*h.temperature_2m.get(i)?)?,
                code: (*h.weather_code.get(i)?)?,
                precipitation_chance: h.precipitation_probability.get(i).copied().flatten(),
                day: h.is_day.get(i).copied().flatten().unwrap_or(1) != 0,
            })
        })
        .take(24)
        .collect();
    let d = answer.daily;
    let days = (0..d.time.len())
        .filter_map(|i| {
            Some(Day {
                date: d.time[i].clone(),
                code: (*d.weather_code.get(i)?)?,
                high: (*d.temperature_2m_max.get(i)?)?,
                low: (*d.temperature_2m_min.get(i)?)?,
                precipitation: d.precipitation_sum.get(i).copied().flatten().unwrap_or(0.0),
                precipitation_chance: d.precipitation_probability_max.get(i).copied().flatten(),
                sunrise: d.sunrise.get(i).cloned().unwrap_or_default(),
                sunset: d.sunset.get(i).cloned().unwrap_or_default(),
            })
        })
        .collect();
    Ok(Forecast {
        current,
        hours,
        days,
    })
}

/// The body of an HTTPS GET of `url`.
fn get(url: &str) -> Result<String, Problem> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .user_agent(concat!("jarvis-weather/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    let mut response = agent.get(url).call()?;
    Ok(response.body_mut().read_to_string()?)
}

/// The places called `name`, best first.
pub fn search(name: &str) -> Result<Vec<Place>, Problem> {
    parse_search(&get(&search_url(name))?, name)
}

/// The forecast for `place`.
pub fn forecast(place: &Place) -> Result<Forecast, Problem> {
    parse_forecast(&get(&forecast_url(place.latitude, place.longitude))?)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const SEARCH_JSON: &str = include_str!("fixtures/search.json");
    pub const FORECAST_JSON: &str = include_str!("fixtures/forecast.json");

    #[test]
    fn names_are_encoded_for_the_url() {
        assert_eq!(encode("Berlin"), "Berlin");
        assert_eq!(encode("New York"), "New%20York");
        assert_eq!(encode("Zürich"), "Z%C3%BCrich");
        assert_eq!(encode("a&b=c?#"), "a%26b%3Dc%3F%23");
        assert_eq!(
            search_url("São Paulo, Brazil"),
            "https://geocoding-api.open-meteo.com/v1/search?name=S%C3%A3o%20Paulo\
             &count=10&language=en&format=json"
        );
        let url = forecast_url(52.52, -13.405);
        assert!(url.starts_with(
            "https://api.open-meteo.com/v1/forecast?latitude=52.5200&longitude=-13.4050&current="
        ));
        assert!(url.contains("&timezone=auto&forecast_days=7"));
        assert!(!url.contains(' '));
    }

    #[test]
    fn places_are_found_and_the_hint_comes_first() {
        let places = parse_search(SEARCH_JSON, "Paris").unwrap();
        assert_eq!(places.len(), 5);
        assert_eq!(places[0].country.as_deref(), Some("France"));
        assert_eq!(places[0].whereabouts(), "Île-de-France Region, France");
        let places = parse_search(SEARCH_JSON, "Paris, Texas").unwrap();
        assert_eq!(places[0].region.as_deref(), Some("Texas"));
        assert_eq!(places[0].whereabouts(), "Texas, United States");
        // Nothing found: no results at all in the answer.
        assert_eq!(
            parse_search(r#"{"generationtime_ms":0.5}"#, "Xyzzy").unwrap(),
            vec![]
        );
        assert!(matches!(
            parse_search("<html>", "Paris"),
            Err(Problem::Garbled(_))
        ));
    }

    #[test]
    fn the_forecast_is_read() {
        let forecast = parse_forecast(FORECAST_JSON).unwrap();
        let now = &forecast.current;
        assert_eq!(now.time, "2026-12-04T15:45");
        assert_eq!((now.temperature, now.feels_like), (1.1, -1.5));
        assert_eq!((now.code, now.day, now.humidity), (3, true, 90.0));
        // From the current hour, for a day.
        assert_eq!(forecast.hours.len(), 24);
        assert_eq!(forecast.hours[0].time, "2026-12-04T15:00");
        assert_eq!(forecast.hours[23].time, "2026-12-05T14:00");
        assert_eq!(forecast.days.len(), 7);
        let today = &forecast.days[0];
        assert_eq!((today.date.as_str(), today.code), ("2026-12-04", 51));
        assert!(today.high >= today.low);
        assert!(today.sunrise.starts_with("2026-12-04T0"));
    }
}
