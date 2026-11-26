# Changelog

## 0.1.0 (Phase 4)
- Native Win32 + Direct2D + DirectWrite + DWM Mica/Acrylic top-edge notch module.
- Standalone centered top hot-edge (~35% width default), drag suppression (so Windows Snap layouts stay unobstructed), taskbar auto-hide style slide animation, zero focus theft (`WS_EX_NOACTIVATE`), and 0 px hidden idle footprint.
- Dashboard tab: 24h/12h clock + date, Open-Meteo weather (manual city or IP geolocation, `°C`/`°F`), CPU/RAM/GPU circular gauges, interactive month calendar, and mini media card.
- Media tab: WinRT SMTC controls & album art, seekable progress bar, WASAPI loopback 24-band FFT visualizer, and LRCLIB live synced/plain lyrics with pin-to-top strip option.
- System tab: CPU, RAM, GPU (PDH), and Network (`↓`/`↑`) sparklines, Disk `C:` bar, and Top 6 processes grouped by name.
- NIP integration: provides `osd.workspace` (compact Workspace OSD hand-off pill), `launcher.actions` (`>dashboard`, `>media`, `>stats`), `settings.schema`, and `tray.actions` (unified Noren tray host election).
