use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDateTime, Timelike, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use tokio::sync::{watch, RwLock};
use tracing::{debug, info, warn};

use crate::config::Config;

const OPEN_METEO_URL: &str = "https://api.open-meteo.com/v1/forecast";
const HOURLY_FORECAST_COUNT: usize = 12;

#[derive(Debug, Clone)]
pub struct HourlyForecast {
    pub hour_label: String,
    pub is_current: bool,
    pub is_midnight: bool,
    pub temperature_c: f64,
    pub weather_code: u8,
    pub precip_prob: Option<u8>,
}

#[derive(Debug, Clone)]
pub struct WeatherSnapshot {
    pub temperature_c: f64,
    pub weather_code: u8,
    pub wind_speed_kmh: f64,
    pub temp_max_c: Option<f64>,
    pub temp_min_c: Option<f64>,
    pub precip_prob_max: Option<u8>,
    pub hourly: Vec<HourlyForecast>,
    pub updated_at: DateTime<Utc>,
}

impl WeatherSnapshot {
    pub fn condition_label(&self) -> &'static str {
        wmo_weather_label(self.weather_code)
    }
}

pub type SharedWeather = Arc<RwLock<Option<WeatherSnapshot>>>;

#[derive(Debug, Deserialize)]
struct OpenMeteoResponse {
    current: OpenMeteoCurrent,
    daily: Option<OpenMeteoDaily>,
    hourly: Option<OpenMeteoHourly>,
}

#[derive(Debug, Deserialize)]
struct OpenMeteoCurrent {
    temperature_2m: f64,
    weather_code: u8,
    wind_speed_10m: f64,
}

#[derive(Debug, Deserialize)]
struct OpenMeteoDaily {
    #[serde(default)]
    temperature_2m_max: Vec<Option<f64>>,
    #[serde(default)]
    temperature_2m_min: Vec<Option<f64>>,
    #[serde(default)]
    precipitation_probability_max: Vec<Option<f64>>,
}

#[derive(Debug, Deserialize)]
struct OpenMeteoHourly {
    #[serde(default)]
    time: Vec<String>,
    #[serde(default)]
    temperature_2m: Vec<Option<f64>>,
    #[serde(default)]
    weather_code: Vec<Option<u8>>,
    #[serde(default)]
    precipitation_probability: Vec<Option<f64>>,
}

pub fn spawn_weather_poller(config: Config, store: SharedWeather, notify: watch::Sender<u64>) {
    tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("failed to build Open-Meteo HTTP client");

        info!(
            latitude = config.latitude,
            longitude = config.longitude,
            timezone = config.timezone.name(),
            poll_secs = config.weather_poll_secs,
            "weather poller started"
        );

        let mut ticker = tokio::time::interval(Duration::from_secs(config.weather_poll_secs));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            ticker.tick().await;
            let started = Instant::now();
            debug!(
                url = OPEN_METEO_URL,
                latitude = config.latitude,
                longitude = config.longitude,
                "fetching weather forecast"
            );

            match fetch_weather(&client, &config).await {
                Ok(snapshot) => {
                    let duration_ms = started.elapsed().as_millis() as u64;
                    let updated_local = snapshot.updated_at.with_timezone(&config.timezone);
                    info!(
                        duration_ms,
                        updated_at = %updated_local.format("%H:%M:%S"),
                        temp_c = snapshot.temperature_c,
                        weather_code = snapshot.weather_code,
                        condition = snapshot.condition_label(),
                        wind_kmh = snapshot.wind_speed_kmh,
                        temp_min_c = snapshot.temp_min_c,
                        temp_max_c = snapshot.temp_max_c,
                        precip_prob_max = snapshot.precip_prob_max,
                        hourly_slots = snapshot.hourly.len(),
                        "weather updated"
                    );
                    *store.write().await = Some(snapshot);
                    notify.send_modify(|rev| *rev = rev.wrapping_add(1));
                }
                Err(err) => {
                    let duration_ms = started.elapsed().as_millis() as u64;
                    let has_cached = store.read().await.is_some();
                    warn!(
                        duration_ms,
                        has_cached,
                        error = %err,
                        "weather fetch failed; retaining cached snapshot"
                    );
                }
            }
        }
    });
}

async fn fetch_weather(
    client: &reqwest::Client,
    config: &Config,
) -> Result<WeatherSnapshot, String> {
    let lat = config.latitude.to_string();
    let lon = config.longitude.to_string();
    let tz = config.timezone.name();

    let response = client
        .get(OPEN_METEO_URL)
        .query(&[
            ("latitude", lat.as_str()),
            ("longitude", lon.as_str()),
            ("current", "temperature_2m,weather_code,wind_speed_10m"),
            (
                "daily",
                "temperature_2m_max,temperature_2m_min,precipitation_probability_max",
            ),
            (
                "hourly",
                "temperature_2m,weather_code,precipitation_probability",
            ),
            ("forecast_days", "2"),
            ("timezone", tz),
        ])
        .send()
        .await
        .map_err(|e| format!("HTTP request failed: {e}"))?;

    if !response.status().is_success() {
        return Err(format!("Open-Meteo returned HTTP {}", response.status()));
    }

    let body = response
        .text()
        .await
        .map_err(|e| format!("failed to read response body: {e}"))?;

    parse_open_meteo_json(&body, Utc::now(), config.timezone)
}

fn parse_open_meteo_json(
    json: &str,
    now: DateTime<Utc>,
    tz: Tz,
) -> Result<WeatherSnapshot, String> {
    let parsed: OpenMeteoResponse =
        serde_json::from_str(json).map_err(|e| format!("JSON parse error: {e}"))?;

    let (temp_max_c, temp_min_c, precip_prob_max) = match parsed.daily {
        Some(daily) => (
            daily.temperature_2m_max.first().copied().flatten(),
            daily.temperature_2m_min.first().copied().flatten(),
            daily
                .precipitation_probability_max
                .first()
                .copied()
                .flatten()
                .map(|v| v.round().clamp(0.0, 100.0) as u8),
        ),
        None => (None, None, None),
    };

    let hourly = match parsed.hourly {
        Some(h) => extract_hourly_window(
            &parsed.current,
            &h,
            now.with_timezone(&tz),
            HOURLY_FORECAST_COUNT,
        ),
        None => Vec::new(),
    };

    Ok(WeatherSnapshot {
        temperature_c: parsed.current.temperature_2m,
        weather_code: parsed.current.weather_code,
        wind_speed_kmh: parsed.current.wind_speed_10m,
        temp_max_c,
        temp_min_c,
        precip_prob_max,
        hourly,
        updated_at: now,
    })
}

fn extract_hourly_window(
    current: &OpenMeteoCurrent,
    hourly: &OpenMeteoHourly,
    now_local: DateTime<Tz>,
    count: usize,
) -> Vec<HourlyForecast> {
    if count == 0 {
        return Vec::new();
    }

    let current_hour_naive = now_local
        .naive_local()
        .with_minute(0)
        .and_then(|dt| dt.with_second(0))
        .and_then(|dt| dt.with_nanosecond(0))
        .unwrap_or_else(|| now_local.naive_local());
    let next_hour_cutoff = current_hour_naive + chrono::Duration::hours(1);

    // Find current hour's precipitation probability (if present in the hourly feed).
    let mut current_precip: Option<u8> = None;
    let mut future_slots = Vec::with_capacity(count.saturating_sub(1));

    for (idx, time_str) in hourly.time.iter().enumerate() {
        let Ok(slot_dt) = NaiveDateTime::parse_from_str(time_str, "%Y-%m-%dT%H:%M") else {
            continue;
        };

        let precip = hourly
            .precipitation_probability
            .get(idx)
            .copied()
            .flatten()
            .map(|v| v.round().clamp(0.0, 100.0) as u8);

        if slot_dt == current_hour_naive {
            current_precip = precip;
            continue;
        }

        if slot_dt < next_hour_cutoff {
            continue;
        }

        let Some(temp) = hourly.temperature_2m.get(idx).copied().flatten() else {
            continue;
        };
        let code = hourly.weather_code.get(idx).copied().flatten().unwrap_or(0);
        let hour = slot_dt.hour();

        future_slots.push(HourlyForecast {
            hour_label: format!("{hour:02}"),
            is_current: false,
            is_midnight: hour == 0,
            temperature_c: temp,
            weather_code: code,
            precip_prob: precip,
        });

        if future_slots.len() == count.saturating_sub(1) {
            break;
        }
    }

    let mut result = Vec::with_capacity(count);
    result.push(HourlyForecast {
        hour_label: "Now".to_string(),
        is_current: true,
        is_midnight: false,
        temperature_c: current.temperature_2m,
        weather_code: current.weather_code,
        precip_prob: current_precip,
    });
    result.extend(future_slots);
    result
}

pub fn wmo_weather_label(code: u8) -> &'static str {
    match code {
        0 => "Clear sky",
        1 => "Mainly clear",
        2 => "Partly cloudy",
        3 => "Overcast",
        45 => "Fog",
        48 => "Rime fog",
        51 => "Light drizzle",
        53 => "Moderate drizzle",
        55 => "Dense drizzle",
        56 | 57 => "Freezing drizzle",
        61 => "Slight rain",
        63 => "Moderate rain",
        65 => "Heavy rain",
        66 | 67 => "Freezing rain",
        71 => "Slight snow",
        73 => "Moderate snow",
        75 => "Heavy snow",
        77 => "Snow grains",
        80 => "Slight showers",
        81 => "Moderate showers",
        82 => "Violent showers",
        85 | 86 => "Snow showers",
        95 => "Thunderstorm",
        96 | 99 => "Thunderstorm & hail",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn parses_open_meteo_payload_and_next_12_hours_across_midnight() {
        let mut times = Vec::new();
        let mut temps = Vec::new();
        let mut codes = Vec::new();
        let mut precips = Vec::new();

        // Build 48 hourly entries spanning 2026-12-23 00:00 .. 2026-12-24 23:00
        for day in 23..=24 {
            for hour in 0..24 {
                times.push(format!("\"2026-12-{day:02}T{hour:02}:00\""));
                temps.push(format!("{:.1}", 5.0 + (hour as f64) * 0.25));
                codes.push(if hour % 3 == 0 { "61" } else { "2" }.to_string());
                precips.push(format!("{}", (hour * 4) % 100));
            }
        }

        let sample = format!(
            r#"{{
                "current": {{
                    "temperature_2m": 8.4,
                    "weather_code": 61,
                    "wind_speed_10m": 16.7
                }},
                "daily": {{
                    "temperature_2m_max": [11.2],
                    "temperature_2m_min": [4.9],
                    "precipitation_probability_max": [75]
                }},
                "hourly": {{
                    "time": [{}],
                    "temperature_2m": [{}],
                    "weather_code": [{}],
                    "precipitation_probability": [{}]
                }}
            }}"#,
            times.join(","),
            temps.join(","),
            codes.join(","),
            precips.join(",")
        );

        let tz: Tz = "Europe/London".parse().unwrap();
        // 2026-12-23 22:30 UTC == 22:30 Europe/London -> Now (22:xx) + 23, 00, ..., 09 (12 entries total).
        let now = Utc.with_ymd_and_hms(2026, 12, 23, 22, 30, 0).unwrap();
        let snap = parse_open_meteo_json(&sample, now, tz).expect("failed to parse sample payload");

        assert!((snap.temperature_c - 8.4).abs() < 1e-6);
        assert_eq!(snap.weather_code, 61);
        assert_eq!(snap.condition_label(), "Slight rain");
        assert!((snap.wind_speed_kmh - 16.7).abs() < 1e-6);
        assert_eq!(snap.temp_max_c, Some(11.2));
        assert_eq!(snap.temp_min_c, Some(4.9));
        assert_eq!(snap.precip_prob_max, Some(75));

        assert_eq!(snap.hourly.len(), 12);
        assert_eq!(snap.hourly[0].hour_label, "Now");
        assert!(snap.hourly[0].is_current);
        assert!((snap.hourly[0].temperature_c - 8.4).abs() < 1e-6);
        assert_eq!(snap.hourly[0].weather_code, 61);
        assert_eq!(snap.hourly[0].precip_prob, Some(88)); // 22 * 4 = 88%
        assert_eq!(snap.hourly[1].hour_label, "23");
        assert!(!snap.hourly[1].is_midnight);
        assert_eq!(snap.hourly[2].hour_label, "00");
        assert!(snap.hourly[2].is_midnight);
        assert_eq!(snap.hourly[11].hour_label, "09");
    }

    #[test]
    fn handles_null_daily_values_and_missing_hourly() {
        let sample = r#"{
            "current": {
                "temperature_2m": 12.0,
                "weather_code": 0,
                "wind_speed_10m": 5.0
            },
            "daily": {
                "temperature_2m_max": [15.0],
                "temperature_2m_min": [null],
                "precipitation_probability_max": [null]
            }
        }"#;

        let tz: Tz = "Europe/London".parse().unwrap();
        let snap =
            parse_open_meteo_json(sample, Utc::now(), tz).expect("failed to parse null fields");
        assert_eq!(snap.temp_max_c, Some(15.0));
        assert_eq!(snap.temp_min_c, None);
        assert_eq!(snap.precip_prob_max, None);
        assert!(snap.hourly.is_empty());
    }
}
