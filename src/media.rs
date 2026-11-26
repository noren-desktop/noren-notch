use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::Interface;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession,
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionMediaProperties,
    GlobalSystemMediaTransportControlsSessionPlaybackInfo,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Media::MediaPlaybackAutoRepeatMode;
use windows::Storage::Streams::DataReader;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapDecoder,
    IWICFormatConverter, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeMedianCut, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_APP_MEDIA_UPDATED: u32 = WM_APP + 23;

static FALLBACK_SHUFFLE: AtomicBool = AtomicBool::new(false);
static FALLBACK_REPEAT: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Debug)]
pub struct DecodedArt {
    pub width: u32,
    pub height: u32,
    pub pbgra: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct MediaInfo {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub source: String,
    pub playing: bool,
    pub shuffle: bool,
    pub repeat: &'static str,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub art_key: String,
    pub art: Option<DecodedArt>,
}

#[derive(Clone, Debug)]
pub enum MediaCommand {
    Toggle,
    Next,
    Prev,
    Shuffle,
    Repeat,
    Seek(u64),
}

fn current_session() -> Option<GlobalSystemMediaTransportControlsSession> {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .ok()?
        .get()
        .ok()?;
    manager.GetCurrentSession().ok()
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn winrt_to_unix_ms(ticks: i64) -> u64 {
    const EPOCH_DIFF: i64 = 116_444_736_000_000_000;
    if ticks < EPOCH_DIFF {
        0
    } else {
        ((ticks - EPOCH_DIFF) / 10_000) as u64
    }
}

fn pretty_source(raw: &str) -> String {
    let base = raw.split('!').next().unwrap_or(raw);
    base.trim_end_matches(".exe").to_string()
}

fn repeat_mode_to_str(mode: MediaPlaybackAutoRepeatMode) -> &'static str {
    match mode {
        MediaPlaybackAutoRepeatMode::List => "list",
        MediaPlaybackAutoRepeatMode::Track => "track",
        _ => "off",
    }
}

fn fallback_repeat_str() -> &'static str {
    match FALLBACK_REPEAT.load(Ordering::Relaxed) {
        1 => "list",
        2 => "track",
        _ => "off",
    }
}

fn read_shuffle_repeat(
    playback: Option<&GlobalSystemMediaTransportControlsSessionPlaybackInfo>,
) -> (bool, &'static str) {
    let shuffle = playback
        .and_then(|p| p.IsShuffleActive().ok())
        .and_then(|r| r.Value().ok())
        .unwrap_or_else(|| FALLBACK_SHUFFLE.load(Ordering::Relaxed));
    let repeat = playback
        .and_then(|p| p.AutoRepeatMode().ok())
        .and_then(|r| r.Value().ok())
        .map(repeat_mode_to_str)
        .unwrap_or_else(fallback_repeat_str);
    (shuffle, repeat)
}

fn decode_image_to_pbgra(bytes: &[u8]) -> Option<DecodedArt> {
    if bytes.is_empty() {
        return None;
    }
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder: IWICBitmapDecoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut w: u32 = 0;
        let mut h: u32 = 0;
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > 2048 || h > 2048 {
            return None;
        }
        let converter: IWICFormatConverter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeMedianCut,
            )
            .ok()?;
        let stride = w * 4;
        let mut pbgra = vec![0u8; (stride * h) as usize];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut pbgra)
            .ok()?;
        let _ = Interface::as_raw(&converter);
        Some(DecodedArt {
            width: w,
            height: h,
            pbgra,
        })
    }
}

fn read_art(props: &GlobalSystemMediaTransportControlsSessionMediaProperties) -> Option<DecodedArt> {
    let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()? as u32;
    if size == 0 || size > 8_000_000 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    reader.LoadAsync(size).ok()?.get().ok()?;
    let mut buf = vec![0u8; size as usize];
    reader.ReadBytes(&mut buf).ok()?;
    decode_image_to_pbgra(&buf)
}

fn read_media(prev_art_key: Option<&str>, prev_art: Option<&DecodedArt>) -> Option<MediaInfo> {
    let session = current_session()?;
    let props = session.TryGetMediaPropertiesAsync().ok()?.get().ok()?;

    let title = props.Title().map(|s| s.to_string()).unwrap_or_default();
    let artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
    let album = props.AlbumTitle().map(|s| s.to_string()).unwrap_or_default();
    if title.is_empty() && artist.is_empty() {
        return None;
    }
    let source = session
        .SourceAppUserModelId()
        .map(|s| pretty_source(&s.to_string()))
        .unwrap_or_default();

    let playback = session.GetPlaybackInfo().ok();
    let playing = playback
        .as_ref()
        .and_then(|i| i.PlaybackStatus().ok())
        .is_some_and(|s| s == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
    let (shuffle, repeat) = read_shuffle_repeat(playback.as_ref());

    let (position_ms, duration_ms) = match session.GetTimelineProperties() {
        Ok(t) => {
            let ticks = |r: windows::core::Result<windows::Foundation::TimeSpan>| {
                r.map(|d| d.Duration).unwrap_or(0)
            };
            let start = ticks(t.StartTime());
            let end = ticks(t.EndTime());
            let pos = ticks(t.Position());
            let duration = ((end - start).max(0) / 10_000) as u64;
            let mut position = ((pos - start).max(0) / 10_000) as u64;
            if playing {
                if let Ok(updated) = t.LastUpdatedTime() {
                    let updated_ms = winrt_to_unix_ms(updated.UniversalTime);
                    if updated_ms > 0 {
                        position += unix_now_ms().saturating_sub(updated_ms);
                    }
                }
            }
            if duration > 0 {
                position = position.min(duration);
            }
            (position, duration)
        }
        Err(_) => (0, 0),
    };

    let base_key = format!("{title}|{artist}|{album}");
    let (art_key, art) = if prev_art_key == Some(base_key.as_str()) && prev_art.is_some() {
        (base_key, prev_art.cloned())
    } else {
        match read_art(&props) {
            Some(decoded) => (base_key, Some(decoded)),
            None => (format!("{base_key}#noart"), None),
        }
    };

    Some(MediaInfo {
        title,
        artist,
        album,
        source,
        playing,
        shuffle,
        repeat,
        position_ms,
        duration_ms,
        art_key,
        art,
    })
}

fn exec_media_command(cmd: MediaCommand) {
    let Some(session) = current_session() else {
        return;
    };
    match cmd {
        MediaCommand::Toggle => {
            let _ = session.TryTogglePlayPauseAsync().and_then(|op| op.get());
        }
        MediaCommand::Next => {
            let _ = session.TrySkipNextAsync().and_then(|op| op.get());
        }
        MediaCommand::Prev => {
            let _ = session.TrySkipPreviousAsync().and_then(|op| op.get());
        }
        MediaCommand::Shuffle => {
            let playback = session.GetPlaybackInfo().ok();
            let (current, _) = read_shuffle_repeat(playback.as_ref());
            let next = !current;
            FALLBACK_SHUFFLE.store(next, Ordering::Relaxed);
            let _ = session.TryChangeShuffleActiveAsync(next).and_then(|op| op.get());
        }
        MediaCommand::Repeat => {
            let playback = session.GetPlaybackInfo().ok();
            let (_, current) = read_shuffle_repeat(playback.as_ref());
            let (next_code, next_mode) = match current {
                "off" => (1, MediaPlaybackAutoRepeatMode::List),
                "list" => (2, MediaPlaybackAutoRepeatMode::Track),
                _ => (0, MediaPlaybackAutoRepeatMode::None),
            };
            FALLBACK_REPEAT.store(next_code, Ordering::Relaxed);
            let _ = session
                .TryChangeAutoRepeatModeAsync(next_mode)
                .and_then(|op| op.get());
        }
        MediaCommand::Seek(pos_ms) => {
            let ticks = (pos_ms as i64).saturating_mul(10_000);
            let _ = session
                .TryChangePlaybackPositionAsync(ticks)
                .and_then(|op| op.get());
        }
    }
}

pub struct MediaService {
    latest: Arc<Mutex<Option<MediaInfo>>>,
    active: Arc<(Mutex<bool>, Condvar)>,
    cmd_tx: mpsc::Sender<MediaCommand>,
    stop: Arc<AtomicBool>,
    poll_worker: Option<JoinHandle<()>>,
    cmd_worker: Option<JoinHandle<()>>,
}

impl MediaService {
    pub fn start(hwnd_raw: isize) -> Self {
        let latest = Arc::new(Mutex::new(None::<MediaInfo>));
        let active = Arc::new((Mutex::new(false), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel::<MediaCommand>();

        let latest_poll = Arc::clone(&latest);
        let active_poll = Arc::clone(&active);
        let stop_poll = Arc::clone(&stop);

        let poll_worker = thread::spawn(move || {
            unsafe {
                let _ = RoInitialize(RO_INIT_MULTITHREADED);
            }
            let mut prev_key: Option<String> = None;
            let mut prev_art: Option<DecodedArt> = None;

            while !stop_poll.load(Ordering::Acquire) {
                let info = read_media(prev_key.as_deref(), prev_art.as_ref());
                if let Some(ref m) = info {
                    prev_key = Some(m.art_key.clone());
                    prev_art = m.art.clone();
                } else {
                    prev_key = None;
                    prev_art = None;
                }

                if let Ok(mut g) = latest_poll.lock() {
                    *g = info;
                }
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_APP_MEDIA_UPDATED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }

                let is_active = active_poll.0.lock().map(|g| *g).unwrap_or(false);
                let interval = if is_active {
                    Duration::from_millis(500)
                } else {
                    Duration::from_millis(2500)
                };
                let (lock, cvar) = &*active_poll;
                if let Ok(guard) = lock.lock() {
                    let _ = cvar.wait_timeout(guard, interval);
                }
            }
        });

        let stop_cmd = Arc::clone(&stop);
        let active_cmd = Arc::clone(&active);
        let cmd_worker = thread::spawn(move || {
            unsafe {
                let _ = RoInitialize(RO_INIT_MULTITHREADED);
            }
            while let Ok(cmd) = cmd_rx.recv() {
                if stop_cmd.load(Ordering::Acquire) {
                    break;
                }
                exec_media_command(cmd);
                let (_, cvar) = &*active_cmd;
                cvar.notify_all();
            }
        });

        Self {
            latest,
            active,
            cmd_tx,
            stop,
            poll_worker: Some(poll_worker),
            cmd_worker: Some(cmd_worker),
        }
    }

    pub fn set_active(&self, val: bool) {
        let (lock, cvar) = &*self.active;
        if let Ok(mut g) = lock.lock() {
            if *g != val {
                *g = val;
                cvar.notify_all();
            }
        }
    }

    pub fn send_cmd(&self, cmd: MediaCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn snapshot(&self) -> Option<MediaInfo> {
        self.latest.lock().ok().and_then(|g| g.clone())
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        let (_, cvar) = &*self.active;
        cvar.notify_all();
        let _ = self.cmd_tx.send(MediaCommand::Toggle);
        if let Some(h) = self.poll_worker.take() {
            let _ = h.join();
        }
        if let Some(h) = self.cmd_worker.take() {
            let _ = h.join();
        }
    }
}

impl Drop for MediaService {
    fn drop(&mut self) {
        self.shutdown();
    }
}
