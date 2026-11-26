# noren-notch

Top-edge native Windows 11 notch module for Noren.

- **Stack:** Native Win32 + Direct2D + DirectWrite + DWM Mica/Acrylic (Control Center via `noren-sdk` WinUI 3 child process `--control-center`).
- **Features:** Dashboard (clock, Open-Meteo weather, gauges, calendar, mini media), Media (SMTC + WASAPI FFT visualizer + LRCLIB live & pinned lyrics), System Stats (CPU/RAM/GPU/Net graphs, Disk `C:`, Top processes), and `noren-wm` Workspace OSD hand-off.

## Build & Verify

```powershell
cargo test
cargo build --release
.\target\release\noren-notch.exe --nip-self-test
```
