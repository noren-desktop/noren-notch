use std::collections::HashMap;
use std::ffi::c_void;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::http::{http_get, url_encode};

pub const WM_APP_LYRICS_UPDATED: u32 = WM_APP + 22;

const MAX_CACHE_ITEMS: usize = 40;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LyricLine {
    pub time_ms: u64,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum LyricsResult {
    Synced(Vec<LyricLine>),
    Plain(Vec<String>),
    Instrumental,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LyricsStatus {
    Idle,
    Loading,
    Ready,
    Error,
}

#[derive(Clone, Debug)]
pub struct LyricsSnapshot {
    #[allow(dead_code)]
    pub track_key: String,
    pub status: LyricsStatus,
    pub data: LyricsResult,
}

impl Default for LyricsSnapshot {
    fn default() -> Self {
        Self {
            track_key: String::new(),
            status: LyricsStatus::Idle,
            data: LyricsResult::None,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrcLibRecord {
    duration: Option<f64>,
    instrumental: Option<bool>,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct DiskLyricsCache {
    order: Vec<String>,
    entries: HashMap<String, LyricsResult>,
}

impl Default for DiskLyricsCache {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            entries: HashMap::new(),
        }
    }
}

fn cache_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("Noren").join("notch").join("lyrics_cache.json")
}

fn load_disk_cache() -> DiskLyricsCache {
    let Ok(text) = fs::read_to_string(cache_path()) else {
        return DiskLyricsCache::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_disk_cache(cache: &DiskLyricsCache) {
    let path = cache_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(cache) {
        let _ = fs::write(path, json);
    }
}

fn strip_bracketed_noise(raw: &str) -> String {
    const NOISE: &[&str] = &[
        "official",
        "lyric",
        "lyrics",
        "audio",
        "video",
        "mv",
        "hd",
        "4k",
        "visualizer",
        "remaster",
        "explicit",
    ];
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let close = match ch {
            '(' => Some(')'),
            '[' => Some(']'),
            '【' => Some('】'),
            _ => None,
        };
        if let Some(end_ch) = close {
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == end_ch) {
                let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                let lower = inner.to_ascii_lowercase();
                if NOISE.iter().any(|kw| lower.contains(kw)) {
                    i += rel_end + 2;
                    continue;
                }
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

pub fn clean_meta(raw_title: &str, raw_artist: &str) -> (String, String) {
    let mut title = strip_bracketed_noise(raw_title);
    if let Some(pipe_idx) = title.find(" | ") {
        title.truncate(pipe_idx);
    }
    title = title.trim().to_string();

    let mut artist = raw_artist.trim().to_string();
    if let Some(stripped) = artist
        .strip_suffix(" - Topic")
        .or_else(|| artist.strip_suffix(" - topic"))
    {
        artist = stripped.trim().to_string();
    }
    for sep in [",", "&", " feat.", " ft.", " Feat.", " Ft."] {
        if let Some(idx) = artist.find(sep) {
            artist.truncate(idx);
        }
    }
    artist = artist.trim().to_string();

    let artist_prefix = format!("{} - ", artist.to_ascii_lowercase());
    if artist.is_empty() || title.to_ascii_lowercase().starts_with(&artist_prefix) {
        if let Some(dash) = title.find(" - ") {
            if artist.is_empty() {
                artist = title[..dash].trim().to_string();
            }
            title = title[dash + 3..].trim().to_string();
        }
    }

    if title.is_empty() {
        title = raw_title.trim().to_string();
    }
    (title, artist)
}

/// Parses `[mm:ss.xx]` LRC lyrics into sorted `LyricLine` entries.
pub fn parse_lrc(lrc: &str) -> Vec<LyricLine> {
    let mut raw = Vec::new();
    for line in lrc.lines() {
        let mut rest = line.trim();
        let mut times = Vec::new();
        while rest.starts_with('[') {
            let Some(close_idx) = rest.find(']') else {
                break;
            };
            let tag = &rest[1..close_idx];
            let Some((min_s, sec_part)) = tag.split_once(':') else {
                break;
            };
            let Ok(min) = min_s.parse::<u64>() else {
                break;
            };
            let (sec_s, frac_s) = if let Some((s, f)) = sec_part.split_once('.') {
                (s, f)
            } else if let Some((s, f)) = sec_part.split_once(':') {
                (s, f)
            } else {
                (sec_part, "0")
            };
            let Ok(sec) = sec_s.parse::<u64>() else {
                break;
            };
            let frac_ms = match frac_s.len() {
                0 => 0,
                1 => frac_s.parse::<u64>().unwrap_or(0) * 100,
                2 => frac_s.parse::<u64>().unwrap_or(0) * 10,
                _ => frac_s[..3].parse::<u64>().unwrap_or(0),
            };
            times.push(min * 60_000 + sec * 1000 + frac_ms);
            rest = rest[close_idx + 1..].trim_start();
        }
        if times.is_empty() {
            continue;
        }
        let text = rest.trim().to_string();
        for time_ms in times {
            raw.push(LyricLine {
                time_ms,
                text: text.clone(),
            });
        }
    }

    raw.sort_by_key(|l| l.time_ms);

    let mut cleaned: Vec<LyricLine> = Vec::new();
    for item in raw {
        if item.text.is_empty() {
            if cleaned.last().is_some_and(|l| l.text != "♪") {
                cleaned.push(LyricLine {
                    time_ms: item.time_ms,
                    text: "♪".to_string(),
                });
            }
        } else {
            cleaned.push(item);
        }
    }
    if cleaned.last().is_some_and(|l| l.text == "♪") {
        cleaned.pop();
    }
    cleaned
}

fn record_to_result(rec: &LrcLibRecord) -> LyricsResult {
    if let Some(synced) = rec.synced_lyrics.as_deref() {
        let lines = parse_lrc(synced);
        if !lines.is_empty() {
            return LyricsResult::Synced(lines);
        }
    }
    if let Some(plain) = rec.plain_lyrics.as_deref() {
        let mut lines = Vec::new();
        for l in plain.lines() {
            let t = l.trim();
            if !t.is_empty() || lines.last().is_some_and(|prev: &String| !prev.is_empty()) {
                lines.push(t.to_string());
            }
        }
        if !lines.is_empty() {
            return LyricsResult::Plain(lines);
        }
    }
    if rec.instrumental == Some(true) {
        return LyricsResult::Instrumental;
    }
    LyricsResult::None
}

fn pick_best_match(list: &[LrcLibRecord], duration_sec: u64) -> Option<&LrcLibRecord> {
    let mut best: Option<&LrcLibRecord> = None;
    let mut best_score = f64::NEG_INFINITY;

    for item in list {
        let has_synced = item
            .synced_lyrics
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_plain = item
            .plain_lyrics
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let is_inst = item.instrumental == Some(true);
        if !has_synced && !has_plain && !is_inst {
            continue;
        }

        let mut diff = 0.0;
        if duration_sec > 0 {
            if let Some(d) = item.duration {
                if d > 0.0 {
                    diff = (d - duration_sec as f64).abs();
                    if diff > 18.0 {
                        continue;
                    }
                }
            }
        }

        let base = if has_synced {
            100.0
        } else if has_plain {
            40.0
        } else {
            10.0
        };
        let score = base - diff;
        if score > best_score {
            best_score = score;
            best = Some(item);
        }
    }
    best
}

fn fetch_lyrics_remote(
    raw_title: &str,
    raw_artist: &str,
    album: &str,
    duration_ms: u64,
) -> Result<LyricsResult, String> {
    let (title, artist) = clean_meta(raw_title, raw_artist);
    if title.is_empty() {
        return Ok(LyricsResult::None);
    }
    let duration_sec = if duration_ms > 0 {
        (duration_ms + 500) / 1000
    } else {
        0
    };

    if !artist.is_empty() && !album.is_empty() && duration_sec > 0 {
        let url = format!(
            "https://lrclib.net/api/get?track_name={}&artist_name={}&album_name={}&duration={}",
            url_encode(&title),
            url_encode(&artist),
            url_encode(album),
            duration_sec
        );
        let resp = http_get(&url, 8000)?;
        if (200..300).contains(&resp.status) {
            if let Ok(rec) = serde_json::from_str::<LrcLibRecord>(&resp.body) {
                let parsed = record_to_result(&rec);
                if parsed != LyricsResult::None {
                    return Ok(parsed);
                }
            }
        } else if resp.status != 404 {
            return Err(format!("lrclib {}", resp.status));
        }
    }

    if !artist.is_empty() {
        let url = format!(
            "https://lrclib.net/api/search?track_name={}&artist_name={}",
            url_encode(&title),
            url_encode(&artist)
        );
        let resp = http_get(&url, 8000)?;
        if (200..300).contains(&resp.status) {
            if let Ok(list) = serde_json::from_str::<Vec<LrcLibRecord>>(&resp.body) {
                if let Some(best) = pick_best_match(&list, duration_sec) {
                    return Ok(record_to_result(best));
                }
            }
        } else {
            return Err(format!("lrclib {}", resp.status));
        }
    }

    let q = if artist.is_empty() {
        title
    } else {
        format!("{artist} {title}")
    };
    let url = format!("https://lrclib.net/api/search?q={}", url_encode(&q));
    let resp = http_get(&url, 8000)?;
    if !(200..300).contains(&resp.status) {
        return Err(format!("lrclib {}", resp.status));
    }
    let list = serde_json::from_str::<Vec<LrcLibRecord>>(&resp.body).unwrap_or_default();
    Ok(pick_best_match(&list, duration_sec)
        .map(record_to_result)
        .unwrap_or(LyricsResult::None))
}

pub fn active_lyric_index(lines: &[LyricLine], pos_ms: u64) -> Option<usize> {
    if lines.is_empty() {
        return None;
    }
    let target = pos_ms.saturating_add(150);
    let mut lo = 0usize;
    let mut hi = lines.len();
    while lo < hi {
        let mid = (lo + hi) / 2;
        if lines[mid].time_ms <= target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo.checked_sub(1)
}

#[derive(Clone, Debug)]
struct LyricsRequest {
    track_key: String,
    title: String,
    artist: String,
    album: String,
    duration_ms: u64,
    force: bool,
}

pub struct LyricsService {
    snapshot: Arc<Mutex<LyricsSnapshot>>,
    wakeup: Arc<(Mutex<(Option<LyricsRequest>, u64)>, Condvar)>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl LyricsService {
    pub fn start(hwnd_raw: isize) -> Self {
        let snapshot = Arc::new(Mutex::new(LyricsSnapshot::default()));
        let wakeup = Arc::new((Mutex::new((None::<LyricsRequest>, 0u64)), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let snap_bg = Arc::clone(&snapshot);
        let wake_bg = Arc::clone(&wakeup);
        let stop_bg = Arc::clone(&stop);

        let worker = thread::spawn(move || {
            let mut cache = load_disk_cache();
            let mut last_seq = 0u64;

            while !stop_bg.load(Ordering::Acquire) {
                let req = {
                    let (lock, cvar) = &*wake_bg;
                    let mut guard = lock.lock().unwrap();
                    while !stop_bg.load(Ordering::Acquire) && guard.1 == last_seq {
                        guard = cvar.wait(guard).unwrap();
                    }
                    if stop_bg.load(Ordering::Acquire) {
                        break;
                    }
                    last_seq = guard.1;
                    guard.0.clone()
                };

                let Some(req) = req else {
                    continue;
                };

                if !req.force {
                    if let Some(cached) = cache.entries.get(&req.track_key).cloned() {
                        if let Ok(mut g) = snap_bg.lock() {
                            *g = LyricsSnapshot {
                                track_key: req.track_key.clone(),
                                status: LyricsStatus::Ready,
                                data: cached,
                            };
                        }
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(hwnd_raw as *mut c_void)),
                                WM_APP_LYRICS_UPDATED,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                        continue;
                    }
                }

                if let Ok(mut g) = snap_bg.lock() {
                    *g = LyricsSnapshot {
                        track_key: req.track_key.clone(),
                        status: LyricsStatus::Loading,
                        data: LyricsResult::None,
                    };
                }
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_APP_LYRICS_UPDATED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }

                let res =
                    fetch_lyrics_remote(&req.title, &req.artist, &req.album, req.duration_ms);
                let still_current = {
                    let (lock, _) = &*wake_bg;
                    lock.lock()
                        .ok()
                        .and_then(|g| g.0.as_ref().map(|r| r.track_key == req.track_key))
                        .unwrap_or(false)
                };
                if !still_current {
                    continue;
                }

                match res {
                    Ok(data) => {
                        cache.order.retain(|k| k != &req.track_key);
                        cache.order.push(req.track_key.clone());
                        cache.entries.insert(req.track_key.clone(), data.clone());
                        while cache.order.len() > MAX_CACHE_ITEMS {
                            let oldest = cache.order.remove(0);
                            cache.entries.remove(&oldest);
                        }
                        save_disk_cache(&cache);

                        if let Ok(mut g) = snap_bg.lock() {
                            *g = LyricsSnapshot {
                                track_key: req.track_key.clone(),
                                status: LyricsStatus::Ready,
                                data,
                            };
                        }
                    }
                    Err(_) => {
                        if let Ok(mut g) = snap_bg.lock() {
                            *g = LyricsSnapshot {
                                track_key: req.track_key.clone(),
                                status: LyricsStatus::Error,
                                data: LyricsResult::None,
                            };
                        }
                    }
                }

                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_APP_LYRICS_UPDATED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        });

        Self {
            snapshot,
            wakeup,
            stop,
            worker: Some(worker),
        }
    }

    pub fn request(&self, title: &str, artist: &str, album: &str, duration_ms: u64, force: bool) {
        let track_key = format!(
            "{title}|{artist}|{album}|{}",
            (duration_ms + 500) / 1000
        );
        let (lock, cvar) = &*self.wakeup;
        if let Ok(mut guard) = lock.lock() {
            let same = guard
                .0
                .as_ref()
                .is_some_and(|r| r.track_key == track_key);
            if same && !force {
                return;
            }
            guard.0 = Some(LyricsRequest {
                track_key,
                title: title.to_string(),
                artist: artist.to_string(),
                album: album.to_string(),
                duration_ms,
                force,
            });
            guard.1 = guard.1.wrapping_add(1);
            cvar.notify_all();
        }
    }

    pub fn clear(&self) {
        let (lock, _) = &*self.wakeup;
        if let Ok(mut guard) = lock.lock() {
            guard.0 = None;
        }
        if let Ok(mut g) = self.snapshot.lock() {
            *g = LyricsSnapshot::default();
        }
    }

    pub fn snapshot(&self) -> LyricsSnapshot {
        self.snapshot
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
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

impl Drop for LyricsService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_meta_strips_youtube_noise() {
        let (t, a) = clean_meta("Nujabes - Luv(sic) pt3 (Official Audio) | Chill", "Nujabes - Topic");
        assert_eq!(a, "Nujabes");
        assert_eq!(t, "Luv(sic) pt3");
    }

    #[test]
    fn parse_lrc_and_active_index() {
        let lrc = "[00:10.50]First line\n[00:20.00]\n[00:25.25]Second line\n";
        let lines = parse_lrc(lrc);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].time_ms, 10_500);
        assert_eq!(lines[1].text, "♪");
        assert_eq!(lines[2].time_ms, 25_250);
        assert_eq!(active_lyric_index(&lines, 9_000), None);
        assert_eq!(active_lyric_index(&lines, 10_500), Some(0));
        assert_eq!(active_lyric_index(&lines, 26_000), Some(2));
    }
}
