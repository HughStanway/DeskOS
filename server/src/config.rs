use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use chrono_tz::Tz;
use serde::Deserialize;

#[derive(Debug, Clone)]
pub struct CalDavAccount {
    pub name: String,
    pub url: String,
    pub username: String,
    pub password: String,
    pub include: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    Compact,
    Json,
}

#[derive(Debug, Clone)]
pub struct LoggingConfig {
    pub level: String,
    pub format: LogFormat,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            format: LogFormat::Compact,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub screen_width: u32,
    pub screen_height: u32,
    pub bind_addr: String,
    pub latitude: f64,
    pub longitude: f64,
    pub timezone: Tz,
    pub weather_poll_secs: u64,
    pub calendar_poll_secs: u64,
    pub calendar_lookahead_days: u32,
    pub calendars: Vec<CalDavAccount>,
    pub logging: LoggingConfig,
}

#[derive(Debug, Deserialize)]
struct RawConfig {
    display: RawDisplay,
    server: RawServer,
    weather: RawWeather,
    calendar: RawCalendarSettings,
    #[serde(default)]
    calendars: Vec<RawCalDavAccount>,
    #[serde(default)]
    logging: Option<RawLogging>,
}

#[derive(Debug, Deserialize)]
struct RawLogging {
    #[serde(default)]
    level: Option<String>,
    #[serde(default)]
    format: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawDisplay {
    width: u32,
    height: u32,
}

#[derive(Debug, Deserialize)]
struct RawServer {
    bind_addr: String,
}

#[derive(Debug, Deserialize)]
struct RawWeather {
    latitude: f64,
    longitude: f64,
    timezone: String,
    poll_secs: u64,
}

#[derive(Debug, Deserialize)]
struct RawCalendarSettings {
    poll_secs: u64,
    lookahead_days: u32,
}

#[derive(Debug, Deserialize)]
struct RawCalDavAccount {
    name: String,
    url: String,
    username: String,
    password: String,
    #[serde(default)]
    include: Vec<String>,
}

impl Config {
    pub fn from_toml_file(path: &Path) -> Result<Self, String> {
        let content = fs::read_to_string(path).map_err(|err| match err.kind() {
            ErrorKind::NotFound => format!(
                "Configuration file '{}' not found (copy config.example.toml to config.toml)",
                path.display()
            ),
            _ => format!(
                "Failed to read configuration file '{}': {err}",
                path.display()
            ),
        })?;

        Self::from_toml_str(&content)
    }

    pub fn from_toml_str(content: &str) -> Result<Self, String> {
        let raw: RawConfig =
            toml::from_str(content).map_err(|e| format!("Invalid TOML configuration: {e}"))?;

        if raw.display.width == 0 {
            return Err("display.width must be greater than 0".to_string());
        }
        if raw.display.height == 0 {
            return Err("display.height must be greater than 0".to_string());
        }

        let bind_addr = raw.server.bind_addr.trim().to_string();
        if bind_addr.is_empty() {
            return Err("server.bind_addr must not be empty".to_string());
        }

        if !(-90.0..=90.0).contains(&raw.weather.latitude) {
            return Err(format!(
                "weather.latitude must be between -90 and 90, got {}",
                raw.weather.latitude
            ));
        }
        if !(-180.0..=180.0).contains(&raw.weather.longitude) {
            return Err(format!(
                "weather.longitude must be between -180 and 180, got {}",
                raw.weather.longitude
            ));
        }

        let tz_raw = raw.weather.timezone.trim();
        let timezone: Tz = tz_raw.parse().map_err(|_| {
            format!("Invalid weather.timezone '{tz_raw}' (expected IANA name like Europe/London)")
        })?;

        if raw.weather.poll_secs == 0 {
            return Err("weather.poll_secs must be greater than 0".to_string());
        }
        if raw.calendar.poll_secs == 0 {
            return Err("calendar.poll_secs must be greater than 0".to_string());
        }
        if raw.calendar.lookahead_days == 0 {
            return Err("calendar.lookahead_days must be greater than 0".to_string());
        }

        let mut calendars = Vec::with_capacity(raw.calendars.len());
        for (idx, cal) in raw.calendars.into_iter().enumerate() {
            let name = cal.name.trim().to_string();
            let url = cal.url.trim().to_string();
            let username = cal.username.trim().to_string();
            let password = cal.password.trim().to_string();

            if name.is_empty() {
                return Err(format!("calendars[{idx}].name must not be empty"));
            }
            if url.is_empty() || (!url.starts_with("https://") && !url.starts_with("http://")) {
                return Err(format!(
                    "calendars[{idx}].url must be an http:// or https:// URL"
                ));
            }
            if username.is_empty() {
                return Err(format!("calendars[{idx}].username must not be empty"));
            }
            if password.is_empty() {
                return Err(format!("calendars[{idx}].password must not be empty"));
            }

            let include = cal
                .include
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();

            calendars.push(CalDavAccount {
                name,
                url,
                username,
                password,
                include,
            });
        }

        let logging = match raw.logging {
            None => LoggingConfig::default(),
            Some(raw_log) => {
                let level = raw_log
                    .level
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "info".to_string());
                match level.as_str() {
                    "trace" | "debug" | "info" | "warn" | "error" => {}
                    _ => {
                        return Err(format!(
                            "Invalid logging.level '{level}' (expected trace, debug, info, warn, or error)"
                        ));
                    }
                }

                let format_raw = raw_log
                    .format
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "compact".to_string());
                let format = match format_raw.as_str() {
                    "compact" => LogFormat::Compact,
                    "json" => LogFormat::Json,
                    _ => {
                        return Err(format!(
                            "Invalid logging.format '{format_raw}' (expected compact or json)"
                        ));
                    }
                };

                LoggingConfig { level, format }
            }
        };

        Ok(Self {
            screen_width: raw.display.width,
            screen_height: raw.display.height,
            bind_addr,
            latitude: raw.weather.latitude,
            longitude: raw.weather.longitude,
            timezone,
            weather_poll_secs: raw.weather.poll_secs,
            calendar_poll_secs: raw.calendar.poll_secs,
            calendar_lookahead_days: raw.calendar.lookahead_days,
            calendars,
            logging,
        })
    }

    pub fn frame_bytes(&self) -> usize {
        (self.screen_width as usize) * (self.screen_height as usize) * 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_TOML: &str = r#"
[display]
width = 1024
height = 600

[server]
bind_addr = "0.0.0.0:8080"

[weather]
latitude = 53.4808
longitude = -2.2426
timezone = "America/New_York"
poll_secs = 300

[calendar]
poll_secs = 600
lookahead_days = 5

[[calendars]]
name = "iCloud"
url = "https://caldav.icloud.com/"
username = "user@icloud.com"
password = "app-specific-password"
include = ["Personal", "Work"]
"#;

    #[test]
    fn parses_complete_toml_config() {
        let cfg = Config::from_toml_str(VALID_TOML).expect("valid config failed");
        assert_eq!(cfg.screen_width, 1024);
        assert_eq!(cfg.screen_height, 600);
        assert_eq!(cfg.frame_bytes(), 1024 * 600 * 2);
        assert_eq!(cfg.bind_addr, "0.0.0.0:8080");
        assert!((cfg.latitude - 53.4808).abs() < 1e-6);
        assert!((cfg.longitude - (-2.2426)).abs() < 1e-6);
        assert_eq!(cfg.timezone.name(), "America/New_York");
        assert_eq!(cfg.weather_poll_secs, 300);
        assert_eq!(cfg.calendar_poll_secs, 600);
        assert_eq!(cfg.calendar_lookahead_days, 5);
        assert_eq!(cfg.calendars.len(), 1);
        assert_eq!(cfg.calendars[0].name, "iCloud");
        assert_eq!(cfg.calendars[0].include, vec!["Personal", "Work"]);
        assert_eq!(cfg.logging.level, "info");
        assert_eq!(cfg.logging.format, LogFormat::Compact);
    }

    #[test]
    fn parses_optional_logging_section() {
        let with_logging = format!(
            "{VALID_TOML}\n[logging]\nlevel = \"debug\"\nformat = \"json\"\n"
        );
        let cfg = Config::from_toml_str(&with_logging).expect("logging config failed");
        assert_eq!(cfg.logging.level, "debug");
        assert_eq!(cfg.logging.format, LogFormat::Json);

        let bad_level = format!("{VALID_TOML}\n[logging]\nlevel = \"loud\"\n");
        assert!(Config::from_toml_str(&bad_level).is_err());

        let bad_fmt = format!("{VALID_TOML}\n[logging]\nformat = \"yaml\"\n");
        assert!(Config::from_toml_str(&bad_fmt).is_err());
    }

    #[test]
    fn allows_empty_calendars_list() {
        let minimal = r#"
[display]
width = 800
height = 480

[server]
bind_addr = "127.0.0.1:3000"

[weather]
latitude = 51.5072
longitude = -0.1276
timezone = "Europe/London"
poll_secs = 900

[calendar]
poll_secs = 900
lookahead_days = 7
"#;
        let cfg = Config::from_toml_str(minimal).expect("minimal config failed");
        assert!(cfg.calendars.is_empty());
    }

    #[test]
    fn rejects_invalid_values() {
        let bad_width = VALID_TOML.replace("width = 1024", "width = 0");
        assert!(Config::from_toml_str(&bad_width).is_err());

        let bad_tz = VALID_TOML.replace("America/New_York", "Mars/Olympus");
        assert!(Config::from_toml_str(&bad_tz).is_err());

        let bad_lat = VALID_TOML.replace("53.4808", "120.0");
        assert!(Config::from_toml_str(&bad_lat).is_err());

        let bad_url = VALID_TOML.replace("https://caldav.icloud.com/", "ftp://example.com");
        assert!(Config::from_toml_str(&bad_url).is_err());
    }

    #[test]
    fn errors_when_config_file_missing() {
        let missing = Path::new("/tmp/deskos-definitely-does-not-exist.toml");
        let err = Config::from_toml_file(missing).expect_err("expected missing file error");
        assert!(err.contains("not found"));
    }
}
