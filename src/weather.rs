use std::ffi::c_void;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::http::{http_get_ok, url_encode};

pub const WM_APP_WEATHER_UPDATED: u32 = WM_APP + 21;

const REFRESH_INTERVAL: Duration = Duration::from_secs(30 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(2 * 60);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WeatherInfo {
    pub query: String,
    pub city: String,
    pub temp_c: f64,
    pub label: String,
    pub glyph: String,
    pub is_day: bool,
}

impl WeatherInfo {
    pub fn display_temp(&self, unit: &str) -> String {
        if unit.eq_ignore_ascii_case("F") {
            let f = (self.temp_c * 9.0 / 5.0 + 32.0).round() as i32;
            format!("{f}°F")
        } else {
            let c = self.temp_c.round() as i32;
            format!("{c}°C")
        }
    }
}

/// WMO weather code -> (description, Segoe Fluent Icons day glyph, night glyph).
pub fn wmo_info(code: i64, is_day: bool) -> (&'static str, &'static str) {
    let (label, day, night) = match code {
        0 => ("Clear", "\u{E706}", "\u{E708}"),
        1 => ("Mainly clear", "\u{E706}", "\u{E708}"),
        2 => ("Partly cloudy", "\u{E753}", "\u{E9C0}"),
        3 => ("Overcast", "\u{E753}", "\u{E753}"),
        45 | 48 => ("Foggy", "\u{E9C0}", "\u{E9C0}"),
        51 => ("Light drizzle", "\u{E9C2}", "\u{E9C2}"),
        53 | 55 => ("Drizzle", "\u{E9C2}", "\u{E9C2}"),
        56 | 57 => ("Freezing drizzle", "\u{E9C2}", "\u{E9C2}"),
        61 => ("Light rain", "\u{E9C2}", "\u{E9C2}"),
        63 => ("Rain", "\u{E9C2}", "\u{E9C2}"),
        65 => ("Heavy rain", "\u{E9C2}", "\u{E9C2}"),
        66 | 67 => ("Freezing rain", "\u{E9C2}", "\u{E9C2}"),
        71 | 73 | 75 | 77 => ("Snow", "\u{E9C8}", "\u{E9C8}"),
        80..=82 => ("Showers", "\u{E9C2}", "\u{E9C2}"),
        85 | 86 => ("Snow showers", "\u{E9C8}", "\u{E9C8}"),
        95..=99 => ("Thunderstorm", "\u{E945}", "\u{E945}"),
        _ => ("Weather", "\u{E9CA}", "\u{E9CA}"),
    };
    (label, if is_day { day } else { night })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct GeoCache {
    query: String,
    lat: f64,
    lon: f64,
    name: String,
}

fn cache_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("Noren").join("notch")
}

fn load_cached_weather() -> Option<WeatherInfo> {
    let path = cache_dir().join("weather_cache.json");
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_cached_weather(info: &WeatherInfo) {
    let dir = cache_dir();
    if fs::create_dir_all(&dir).is_ok() {
        if let Ok(json) = serde_json::to_string_pretty(info) {
            let _ = fs::write(dir.join("weather_cache.json"), json);
        }
    }
}

fn load_cached_geo(query: &str) -> Option<GeoCache> {
    let path = cache_dir().join("geo_cache.json");
    let text = fs::read_to_string(path).ok()?;
    let g: GeoCache = serde_json::from_str(&text).ok()?;
    (g.query == query).then_some(g)
}

fn save_cached_geo(geo: &GeoCache) {
    let dir = cache_dir();
    if fs::create_dir_all(&dir).is_ok() {
        if let Ok(json) = serde_json::to_string_pretty(geo) {
            let _ = fs::write(dir.join("geo_cache.json"), json);
        }
    }
}

fn resolve_geo(city_query: &str) -> Result<GeoCache, String> {
    let trimmed = city_query.trim();
    if let Some(cached) = load_cached_geo(trimmed) {
        return Ok(cached);
    }

    let geo = if trimmed.is_empty() {
        // IP-based geolocation fallback (no API key required).
        let body = http_get_ok("https://ipwho.is/", 8000)?;
        let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        if v.get("success").and_then(Value::as_bool) == Some(false) {
            return Err("ipwho.is geolocation unsuccessful".into());
        }
        let lat = v
            .get("latitude")
            .and_then(Value::as_f64)
            .ok_or("missing latitude")?;
        let lon = v
            .get("longitude")
            .and_then(Value::as_f64)
            .ok_or("missing longitude")?;
        let name = v
            .get("city")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| v.get("region").and_then(Value::as_str))
            .unwrap_or("Local")
            .to_string();
        GeoCache {
            query: String::new(),
            lat,
            lon,
            name,
        }
    } else {
        let url = format!(
            "https://geocoding-api.open-meteo.com/v1/search?name={}&count=1&language=en&format=json",
            url_encode(trimmed)
        );
        let body = http_get_ok(&url, 8000)?;
        let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        let first = v
            .get("results")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .ok_or_else(|| format!("city not found: {trimmed}"))?;
        let lat = first
            .get("latitude")
            .and_then(Value::as_f64)
            .ok_or("missing latitude")?;
        let lon = first
            .get("longitude")
            .and_then(Value::as_f64)
            .ok_or("missing longitude")?;
        let name = first
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(trimmed)
            .to_string();
        GeoCache {
            query: trimmed.to_string(),
            lat,
            lon,
            name,
        }
    };

    save_cached_geo(&geo);
    Ok(geo)
}

fn fetch_weather_for(city_query: &str) -> Result<WeatherInfo, String> {
    let geo = resolve_geo(city_query)?;
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}&current=temperature_2m,weather_code,is_day&timezone=auto",
        geo.lat, geo.lon
    );
    let body = http_get_ok(&url, 8000)?;
    let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let cur = v.get("current").ok_or("missing current weather")?;
    let temp_c = cur
        .get("temperature_2m")
        .and_then(Value::as_f64)
        .ok_or("missing temperature_2m")?;
    let code = cur
        .get("weather_code")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let is_day = cur.get("is_day").and_then(Value::as_i64).unwrap_or(1) == 1;
    let (label, glyph) = wmo_info(code, is_day);

    Ok(WeatherInfo {
        query: city_query.trim().to_string(),
        city: geo.name,
        temp_c,
        label: label.to_string(),
        glyph: glyph.to_string(),
        is_day,
    })
}

pub struct WeatherService {
    latest: Arc<Mutex<Option<WeatherInfo>>>,
    wakeup: Arc<(Mutex<(String, u64)>, Condvar)>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl WeatherService {
    pub fn start(hwnd_raw: isize, initial_city: String) -> Self {
        let initial_cached = load_cached_weather().filter(|w| w.query == initial_city.trim());
        let latest = Arc::new(Mutex::new(initial_cached));
        let wakeup = Arc::new((Mutex::new((initial_city.trim().to_string(), 1u64)), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let latest_bg = Arc::clone(&latest);
        let wakeup_bg = Arc::clone(&wakeup);
        let stop_bg = Arc::clone(&stop);

        let worker = thread::spawn(move || {
            let mut last_seq = 0u64;
            let mut next_fetch = Instant::now();

            while !stop_bg.load(Ordering::Acquire) {
                let city = {
                    let (lock, cvar) = &*wakeup_bg;
                    let mut guard = lock.lock().unwrap();
                    while !stop_bg.load(Ordering::Acquire) && guard.1 == last_seq {
                        let now = Instant::now();
                        if now >= next_fetch {
                            break;
                        }
                        let wait = next_fetch.saturating_duration_since(now);
                        let (g, _) = cvar.wait_timeout(guard, wait).unwrap();
                        guard = g;
                    }
                    if stop_bg.load(Ordering::Acquire) {
                        break;
                    }
                    last_seq = guard.1;
                    guard.0.clone()
                };

                match fetch_weather_for(&city) {
                    Ok(info) => {
                        save_cached_weather(&info);
                        if let Ok(mut g) = latest_bg.lock() {
                            *g = Some(info);
                        }
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(hwnd_raw as *mut c_void)),
                                WM_APP_WEATHER_UPDATED,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                        next_fetch = Instant::now() + REFRESH_INTERVAL;
                    }
                    Err(_) => {
                        next_fetch = Instant::now() + RETRY_INTERVAL;
                    }
                }
            }
        });

        Self {
            latest,
            wakeup,
            stop,
            worker: Some(worker),
        }
    }

    pub fn set_city(&self, city: &str) {
        let trimmed = city.trim().to_string();
        let (lock, cvar) = &*self.wakeup;
        if let Ok(mut g) = lock.lock() {
            if g.0 != trimmed {
                g.0 = trimmed;
                g.1 = g.1.wrapping_add(1);
                cvar.notify_all();
            }
        }
    }

    pub fn snapshot(&self) -> Option<WeatherInfo> {
        self.latest.lock().ok().and_then(|g| g.clone())
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        let (_, cvar) = &*self.wakeup;
        cvar.notify_all();
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WeatherService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wmo_and_unit_conversion() {
        assert_eq!(wmo_info(0, true).0, "Clear");
        assert_eq!(wmo_info(95, false).0, "Thunderstorm");
        let w = WeatherInfo {
            query: String::new(),
            city: "Jakarta".into(),
            temp_c: 30.0,
            label: "Clear".into(),
            glyph: "\u{E706}".into(),
            is_day: true,
        };
        assert_eq!(w.display_temp("C"), "30°C");
        assert_eq!(w.display_temp("F"), "86°F");
    }
}
