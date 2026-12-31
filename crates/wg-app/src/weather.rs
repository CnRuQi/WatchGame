use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use chrono::Utc;
use serde_json::Value;
use tracing::debug;
use wg_core::config::{ReportConfig, UpdateConfig};
use wg_core::handle::CancelSignal;
use wg_core::model::WeatherInfo;
use wg_sensors::SensorEngine;

use crate::daemon::updater::build_ureq_agent;

const GEOCODING_URL_BASE: &str = "https://geocoding-api.open-meteo.com/v1/search";
const FORECAST_URL_BASE: &str = "https://api.open-meteo.com/v1/forecast";
const IP_GEO_URL: &str = "https://get.geojs.io/v1/ip/geo.json";
const HTTP_TIMEOUT_SECS: u64 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
struct WeatherWorkerConfig {
    enabled: bool,
    city: String,
    refresh_mins: u32,
    update: UpdateConfig,
}

impl WeatherWorkerConfig {
    fn from_configs(reports: &ReportConfig, update: &UpdateConfig) -> Self {
        Self {
            enabled: reports.show_weather_location,
            city: reports.weather_city.trim().to_string(),
            refresh_mins: reports.weather_refresh_mins.clamp(10, 180),
            update: update.clone(),
        }
    }
}

struct ActiveWorker {
    cancel: CancelSignal,
    handle: JoinHandle<()>,
}

/// Strictly opt-in background weather fetcher.
///
/// When `reports.show_weather_location` is `false`, no thread is spawned and zero HTTP requests
/// are performed.
pub struct WeatherController {
    sensors: Arc<SensorEngine>,
    config: Arc<Mutex<WeatherWorkerConfig>>,
    worker: Option<ActiveWorker>,
}

impl WeatherController {
    pub fn new(sensors: Arc<SensorEngine>, reports: &ReportConfig, update: &UpdateConfig) -> Self {
        let initial = WeatherWorkerConfig::from_configs(reports, update);
        let mut ctrl = Self {
            sensors,
            config: Arc::new(Mutex::new(initial.clone())),
            worker: None,
        };
        if initial.enabled {
            ctrl.start_worker();
        } else {
            ctrl.sensors.update_weather(None);
        }
        ctrl
    }

    pub fn update_config(&mut self, reports: &ReportConfig, update: &UpdateConfig) {
        let next = WeatherWorkerConfig::from_configs(reports, update);
        let (prev_enabled, changed) = {
            let mut guard = self.config.lock().unwrap_or_else(|e| e.into_inner());
            let prev = guard.clone();
            let changed = prev != next;
            *guard = next.clone();
            (prev.enabled, changed)
        };

        if !next.enabled {
            self.stop_worker();
            self.sensors.update_weather(None);
            return;
        }

        if !prev_enabled || self.worker.is_none() {
            self.start_worker();
        } else if changed {
            // Restart lightweight worker to interrupt wait immediately and refresh with new city/proxy.
            self.stop_worker();
            self.start_worker();
        }
    }

    pub fn shutdown(&mut self) {
        self.stop_worker();
    }

    fn start_worker(&mut self) {
        if self.worker.is_some() {
            return;
        }
        let Ok(cancel) = CancelSignal::new() else {
            debug!("weather worker failed to create CancelSignal");
            return;
        };
        let cancel_bg = cancel.clone();
        let sensors = Arc::clone(&self.sensors);
        let config = Arc::clone(&self.config);
        match thread::Builder::new()
            .name("wg-weather".to_string())
            .spawn(move || weather_worker_loop(sensors, config, cancel_bg))
        {
            Ok(handle) => {
                self.worker = Some(ActiveWorker { cancel, handle });
            }
            Err(err) => {
                debug!(error = %err, "failed to spawn weather worker thread");
            }
        }
    }

    fn stop_worker(&mut self) {
        if let Some(active) = self.worker.take() {
            active.cancel.cancel();
            let _ = active.handle.join();
        }
    }
}

impl Drop for WeatherController {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

fn weather_worker_loop(
    sensors: Arc<SensorEngine>,
    config: Arc<Mutex<WeatherWorkerConfig>>,
    cancel: CancelSignal,
) {
    while !cancel.is_cancelled() {
        let cfg = config.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if !cfg.enabled {
            sensors.update_weather(None);
            break;
        }

        match fetch_weather(&cfg) {
            Ok(info) => {
                if !cancel.is_cancelled() {
                    sensors.update_weather(Some(info));
                }
            }
            Err(err) => {
                debug!(error = %err, city = %cfg.city, "weather refresh failed silently");
            }
        }

        let wait_dur = Duration::from_secs((cfg.refresh_mins.clamp(10, 180) as u64) * 60);
        if cancel.wait_timeout(wait_dur) {
            break;
        }
    }
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

pub fn wmo_code_to_zh(code: i64) -> &'static str {
    match code {
        0 => "晴",
        1 => "大部晴朗",
        2 => "多云",
        3 => "阴",
        45 | 48 => "雾",
        51 | 53 | 55 => "毛毛雨",
        56 | 57 => "冻毛毛雨",
        61 | 63 | 65 => "雨",
        66 | 67 => "冻雨",
        71 | 73 | 75 | 77 => "雪",
        80..=82 => "阵雨",
        85 | 86 => "阵雪",
        95 | 96 | 99 => "雷阵雨",
        _ => "未知",
    }
}

fn parse_geocoding_response(body: &str) -> Result<(String, f64, f64), String> {
    let json: Value = serde_json::from_str(body).map_err(|e| format!("geocoding json: {e}"))?;
    let first = json
        .get("results")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .ok_or_else(|| "no geocoding results".to_string())?;
    let name = first
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let lat = first
        .get("latitude")
        .and_then(Value::as_f64)
        .ok_or_else(|| "missing latitude".to_string())?;
    let lon = first
        .get("longitude")
        .and_then(Value::as_f64)
        .ok_or_else(|| "missing longitude".to_string())?;
    if name.is_empty() {
        return Err("empty city name".to_string());
    }
    Ok((name, lat, lon))
}

fn parse_ip_geo_response(body: &str) -> Result<(String, f64, f64), String> {
    let json: Value = serde_json::from_str(body).map_err(|e| format!("ip geo json: {e}"))?;
    let city = json
        .get("city")
        .and_then(Value::as_str)
        .or_else(|| json.get("region").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string();
    let lat = json
        .get("latitude")
        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .ok_or_else(|| "ip geo missing latitude".to_string())?;
    let lon = json
        .get("longitude")
        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .ok_or_else(|| "ip geo missing longitude".to_string())?;
    Ok((if city.is_empty() { "当前位置".to_string() } else { city }, lat, lon))
}

fn parse_forecast_response(body: &str, city: String) -> Result<WeatherInfo, String> {
    let json: Value = serde_json::from_str(body).map_err(|e| format!("forecast json: {e}"))?;
    let current = json
        .get("current")
        .ok_or_else(|| "forecast missing current".to_string())?;
    let temp_c = current
        .get("temperature_2m")
        .and_then(Value::as_f64)
        .ok_or_else(|| "forecast missing temperature_2m".to_string())? as f32;
    let code = current
        .get("weather_code")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    Ok(WeatherInfo {
        city,
        temp_c,
        condition: wmo_code_to_zh(code).to_string(),
        updated_unix_ms: Utc::now().timestamp_millis(),
    })
}

fn fetch_weather(cfg: &WeatherWorkerConfig) -> Result<WeatherInfo, String> {
    let agent = build_ureq_agent(&cfg.update, HTTP_TIMEOUT_SECS, HTTP_TIMEOUT_SECS)?;
    let (city, lat, lon) = if !cfg.city.is_empty() {
        let encoded = percent_encode_query(&cfg.city);
        let url = format!("{GEOCODING_URL_BASE}?name={encoded}&count=1&language=zh&format=json");
        let body = agent
            .get(&url)
            .call()
            .map_err(|e| format!("geocoding http: {e}"))?
            .into_string()
            .map_err(|e| format!("geocoding read: {e}"))?;
        parse_geocoding_response(&body)?
    } else {
        let body = agent
            .get(IP_GEO_URL)
            .call()
            .map_err(|e| format!("ip geo http: {e}"))?
            .into_string()
            .map_err(|e| format!("ip geo read: {e}"))?;
        parse_ip_geo_response(&body)?
    };

    let forecast_url = format!(
        "{FORECAST_URL_BASE}?latitude={lat:.4}&longitude={lon:.4}&current=temperature_2m,weather_code&timezone=auto"
    );
    let body = agent
        .get(&forecast_url)
        .call()
        .map_err(|e| format!("forecast http: {e}"))?
        .into_string()
        .map_err(|e| format!("forecast read: {e}"))?;
    parse_forecast_response(&body, city)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_encode_and_wmo_codes() {
        assert_eq!(percent_encode_query("Beijing"), "Beijing");
        assert_eq!(percent_encode_query("New York"), "New+York");
        assert_eq!(percent_encode_query("北京"), "%E5%8C%97%E4%BA%AC");
        assert_eq!(wmo_code_to_zh(0), "晴");
        assert_eq!(wmo_code_to_zh(2), "多云");
        assert_eq!(wmo_code_to_zh(63), "雨");
        assert_eq!(wmo_code_to_zh(95), "雷阵雨");
        assert_eq!(wmo_code_to_zh(999), "未知");
    }

    #[test]
    fn parse_open_meteo_payloads() {
        let geo = r#"{"results":[{"name":"北京","latitude":39.9042,"longitude":116.4074}]}"#;
        let (city, lat, lon) = parse_geocoding_response(geo).expect("parse geo");
        assert_eq!(city, "北京");
        assert!((lat - 39.9042).abs() < 0.001);
        assert!((lon - 116.4074).abs() < 0.001);

        let ip_geo = r#"{"city":"Shanghai","latitude":"31.2304","longitude":"121.4737"}"#;
        let (c2, lat2, lon2) = parse_ip_geo_response(ip_geo).expect("parse ip geo");
        assert_eq!(c2, "Shanghai");
        assert!((lat2 - 31.2304).abs() < 0.001);
        assert!((lon2 - 121.4737).abs() < 0.001);

        let fc = r#"{"current":{"temperature_2m":18.4,"weather_code":2}}"#;
        let info = parse_forecast_response(fc, "北京".to_string()).expect("parse forecast");
        assert_eq!(info.city, "北京");
        assert!((info.temp_c - 18.4).abs() < 0.01);
        assert_eq!(info.condition, "多云");
    }
}
