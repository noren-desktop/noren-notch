use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::ManuallyDrop;

use noren_sdk::theme::ResolvedTheme;
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
    D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1Geometry, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT,
    D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_INTERPOLATION_MODE_LINEAR, D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1,
    D2D1_ROUNDED_RECT, D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_SINGLETHREADED, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, IDXGISwapChain2,
    DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows_numerics::{Matrix3x2, Vector2};

use crate::config::NotchConfig;
use crate::lyrics::{active_lyric_index, LyricsResult, LyricsSnapshot, LyricsStatus};
use crate::media::{DecodedArt, MediaInfo};
use crate::nip::WorkspaceOsdPayload;
use crate::stats::{ProcEntry, StatsBundle};
use crate::visualizer::AudioVizFrame;
use crate::weather::WeatherInfo;

pub const FILLET_DIP: f32 = 0.0;
pub const FLOAT_MARGIN_DIP: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotchTab {
    Dashboard,
    Media,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayMode {
    Hidden,
    Compact,
    Panel(NotchTab),
    WorkspaceOsd,
    PinnedLyrics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitAction {
    Tab(NotchTab),
    OpenSettings,
    CalPrev,
    CalReset,
    CalNext,
    MiniOpenMedia,
    MediaPrev,
    MediaToggle,
    MediaNext,
    MediaShuffle,
    MediaRepeat,
    MediaSeek,
    LyricsToggle,
    LyricsPinToggle,
    LyricsRetry,
    UnpinLyrics,
    CompactExpandLast,
    CompactExpandMedia,
    CompactOpenLyrics,
}

#[derive(Clone, Copy, Debug)]
pub struct HitTarget {
    pub rect: D2D_RECT_F,
    pub action: HitAction,
}

pub struct Palette {
    pub shell: D2D1_COLOR_F,
    pub shell_border: D2D1_COLOR_F,
    pub card: D2D1_COLOR_F,
    pub card_alt: D2D1_COLOR_F,
    pub border: D2D1_COLOR_F,
    pub text: D2D1_COLOR_F,
    pub subtext: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub accent_soft: D2D1_COLOR_F,
    pub track: D2D1_COLOR_F,
    pub pill_bg: D2D1_COLOR_F,
    pub sun: D2D1_COLOR_F,
    pub green: D2D1_COLOR_F,
}

pub fn make_palette(theme: ResolvedTheme) -> Palette {
    let accent = D2D1_COLOR_F {
        r: theme.accent_rgb.0 as f32 / 255.0,
        g: theme.accent_rgb.1 as f32 / 255.0,
        b: theme.accent_rgb.2 as f32 / 255.0,
        a: 1.0,
    };
    let accent_soft = D2D1_COLOR_F { a: 0.22, ..accent };
    let shell_alpha = if theme.transparency_enabled { 0.92 } else { 1.0 };

    if theme.is_dark {
        Palette {
            // Fluent Windows 11 Taskbar / Alt+Tab dark surface (#202022)
            shell: c(30.0 / 255.0, 31.0 / 255.0, 34.0 / 255.0, shell_alpha),
            shell_border: c(1.0, 1.0, 1.0, 0.13),
            card: c(1.0, 1.0, 1.0, 0.055),
            card_alt: c(1.0, 1.0, 1.0, 0.09),
            border: c(1.0, 1.0, 1.0, 0.10),
            text: c(0.96, 0.96, 0.98, 1.0),
            subtext: c(0.72, 0.74, 0.78, 0.90),
            accent,
            accent_soft,
            track: c(1.0, 1.0, 1.0, 0.12),
            pill_bg: c(1.0, 1.0, 1.0, 0.095),
            sun: c(1.0, 0.45, 0.45, 0.95),
            green: c(0.38, 0.84, 0.56, 0.95),
        }
    } else {
        Palette {
            // Fluent Windows 11 Taskbar / Alt+Tab light surface (#F3F3F5)
            shell: c(243.0 / 255.0, 243.0 / 255.0, 246.0 / 255.0, shell_alpha.max(0.95)),
            shell_border: c(0.0, 0.0, 0.0, 0.11),
            card: c(0.0, 0.0, 0.0, 0.042),
            card_alt: c(0.0, 0.0, 0.0, 0.075),
            border: c(0.0, 0.0, 0.0, 0.09),
            text: c(0.10, 0.10, 0.12, 1.0),
            subtext: c(0.36, 0.38, 0.42, 0.90),
            accent,
            accent_soft,
            track: c(0.0, 0.0, 0.0, 0.11),
            pill_bg: c(0.0, 0.0, 0.0, 0.07),
            sun: c(0.82, 0.22, 0.22, 0.95),
            green: c(0.14, 0.60, 0.34, 0.95),
        }
    }
}

#[inline]
fn c(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

#[inline]
fn mul_a(col: D2D1_COLOR_F, alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        a: col.a * alpha,
        ..col
    }
}

struct GpuPipeline {
    _d3d: ID3D11Device,
    _d2d_device: ID2D1Device,
    ctx: ID2D1DeviceContext,
    swap: IDXGISwapChain2,
    _back_buf: ID2D1Bitmap1,
    frame_wait: HANDLE,
    _dcomp: IDCompositionDevice,
    _comp_target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    px_w: u32,
    px_h: u32,
    dpi_bits: u32,
}

impl Drop for GpuPipeline {
    fn drop(&mut self) {
        if !self.frame_wait.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.frame_wait);
            }
        }
    }
}

pub struct DcompRenderer {
    d2d_factory: ID2D1Factory1,
    dwrite_factory: IDWriteFactory,
    gpu: Option<GpuPipeline>,
    art_cache: HashMap<String, ID2D1Bitmap>,
    fmt_clock: Option<IDWriteTextFormat>,
    fmt_title: Option<IDWriteTextFormat>,
    fmt_title_center: Option<IDWriteTextFormat>,
    fmt_body: Option<IDWriteTextFormat>,
    fmt_body_center: Option<IDWriteTextFormat>,
    fmt_body_right: Option<IDWriteTextFormat>,
    fmt_small: Option<IDWriteTextFormat>,
    fmt_small_center: Option<IDWriteTextFormat>,
    fmt_small_right: Option<IDWriteTextFormat>,
    fmt_glyph: Option<IDWriteTextFormat>,
    fmt_glyph_lg: Option<IDWriteTextFormat>,
    fmt_lyric_active: Option<IDWriteTextFormat>,
}

impl DcompRenderer {
    pub fn new() -> Result<Self, String> {
        let d2d_factory: ID2D1Factory1 = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?
        };
        let dwrite_factory: IDWriteFactory = unsafe {
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?
        };

        let mut this = Self {
            d2d_factory,
            dwrite_factory,
            gpu: None,
            art_cache: HashMap::new(),
            fmt_clock: None,
            fmt_title: None,
            fmt_title_center: None,
            fmt_body: None,
            fmt_body_center: None,
            fmt_body_right: None,
            fmt_small: None,
            fmt_small_center: None,
            fmt_small_right: None,
            fmt_glyph: None,
            fmt_glyph_lg: None,
            fmt_lyric_active: None,
        };
        this.init_formats();
        Ok(this)
    }

    fn init_formats(&mut self) {
        let mk = |family: PCWSTR,
                  weight,
                  size: f32,
                  align,
                  wrap: bool|
         -> Option<IDWriteTextFormat> {
            unsafe {
                let fmt = self
                    .dwrite_factory
                    .CreateTextFormat(
                        family,
                        None,
                        weight,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        w!("en-us"),
                    )
                    .ok()?;
                let _ = fmt.SetParagraphAlignment(if wrap {
                    DWRITE_PARAGRAPH_ALIGNMENT_NEAR
                } else {
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER
                });
                let _ = fmt.SetTextAlignment(align);
                let _ = fmt.SetWordWrapping(if wrap {
                    DWRITE_WORD_WRAPPING_WRAP
                } else {
                    DWRITE_WORD_WRAPPING_NO_WRAP
                });
                Some(fmt)
            }
        };

        self.fmt_clock = mk(
            w!("Segoe UI Variable Display"),
            DWRITE_FONT_WEIGHT_BOLD,
            28.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            false,
        );
        self.fmt_title = mk(
            w!("Segoe UI Variable Text"),
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            14.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            false,
        );
        self.fmt_title_center = mk(
            w!("Segoe UI Variable Text"),
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            13.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            false,
        );
        self.fmt_body = mk(
            w!("Segoe UI Variable Text"),
            DWRITE_FONT_WEIGHT_NORMAL,
            12.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            false,
        );
        self.fmt_body_center = mk(
            w!("Segoe UI Variable Text"),
            DWRITE_FONT_WEIGHT_NORMAL,
            12.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            false,
        );
        self.fmt_body_right = mk(
            w!("Segoe UI Variable Text"),
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            12.5,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            false,
        );
        self.fmt_small = mk(
            w!("Segoe UI Variable Small"),
            DWRITE_FONT_WEIGHT_NORMAL,
            11.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            false,
        );
        self.fmt_small_center = mk(
            w!("Segoe UI Variable Small"),
            DWRITE_FONT_WEIGHT_NORMAL,
            11.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            false,
        );
        self.fmt_small_right = mk(
            w!("Segoe UI Variable Small"),
            DWRITE_FONT_WEIGHT_NORMAL,
            11.0,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            false,
        );
        self.fmt_glyph = mk(
            w!("Segoe Fluent Icons"),
            DWRITE_FONT_WEIGHT_NORMAL,
            14.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            false,
        );
        self.fmt_glyph_lg = mk(
            w!("Segoe Fluent Icons"),
            DWRITE_FONT_WEIGHT_NORMAL,
            24.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            false,
        );
        self.fmt_lyric_active = mk(
            w!("Segoe UI Variable Text"),
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            13.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            true,
        );
    }

    pub fn frame_wait_handle(&self) -> Option<HANDLE> {
        self.gpu
            .as_ref()
            .map(|g| g.frame_wait)
            .filter(|h| !h.is_invalid())
    }

    pub fn ensure_gpu(&mut self, hwnd: HWND, px_w: u32, px_h: u32, scale: f32) -> bool {
        let px_w = px_w.max(1);
        let px_h = px_h.max(1);
        let dpi = 96.0 * scale;
        let dpi_bits = dpi.to_bits();

        if let Some(ref g) = self.gpu {
            if g.px_w == px_w && g.px_h == px_h && g.dpi_bits == dpi_bits {
                return true;
            }
        }

        self.drop_gpu();

        let created = unsafe { self.build_gpu(hwnd, px_w, px_h, dpi) };
        match created {
            Ok(pipe) => {
                self.gpu = Some(pipe);
                true
            }
            Err(_) => false,
        }
    }

    unsafe fn build_gpu(
        &self,
        hwnd: HWND,
        px_w: u32,
        px_h: u32,
        dpi: f32,
    ) -> Result<GpuPipeline, String> {
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED;
        let mut d3d: Option<ID3D11Device> = None;
        let hr = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d3d),
            None,
            None,
        );
        if hr.is_err() {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )
            .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;
        }
        let d3d = d3d.ok_or("D3D11 device null")?;
        let dxgi_dev: IDXGIDevice = d3d.cast().map_err(|e| e.to_string())?;
        let d2d_device: ID2D1Device = self
            .d2d_factory
            .CreateDevice(&dxgi_dev)
            .map_err(|e| e.to_string())?;
        let ctx: ID2D1DeviceContext = d2d_device
            .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
            .map_err(|e| e.to_string())?;

        let adapter: IDXGIAdapter = dxgi_dev.GetAdapter().map_err(|e| e.to_string())?;
        let dxgi_factory: IDXGIFactory2 = adapter.GetParent().map_err(|e| e.to_string())?;

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: px_w,
            Height: px_h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: Default::default(),
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
        };

        let sc1: IDXGISwapChain1 = dxgi_factory
            .CreateSwapChainForComposition(&d3d, &desc, None)
            .map_err(|e| e.to_string())?;
        let swap: IDXGISwapChain2 = sc1.cast().map_err(|e| e.to_string())?;
        let _ = swap.SetMaximumFrameLatency(1);
        let frame_wait = swap.GetFrameLatencyWaitableObject();

        let back_surface: IDXGISurface = swap.GetBuffer(0).map_err(|e| e.to_string())?;
        let bp = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let back_buf: ID2D1Bitmap1 = ctx
            .CreateBitmapFromDxgiSurface(&back_surface, Some(&bp))
            .map_err(|e| e.to_string())?;
        ctx.SetTarget(&back_buf);
        ctx.SetDpi(dpi, dpi);
        ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

        let dcomp: IDCompositionDevice =
            DCompositionCreateDevice(&dxgi_dev).map_err(|e| e.to_string())?;
        let comp_target: IDCompositionTarget = dcomp
            .CreateTargetForHwnd(hwnd, true)
            .map_err(|e| e.to_string())?;
        let visual: IDCompositionVisual = dcomp.CreateVisual().map_err(|e| e.to_string())?;
        visual.SetContent(&swap).map_err(|e| e.to_string())?;
        comp_target.SetRoot(&visual).map_err(|e| e.to_string())?;
        dcomp.Commit().map_err(|e| e.to_string())?;

        Ok(GpuPipeline {
            _d3d: d3d,
            _d2d_device: d2d_device,
            ctx,
            swap,
            _back_buf: back_buf,
            frame_wait,
            _dcomp: dcomp,
            _comp_target: comp_target,
            _visual: visual,
            px_w,
            px_h,
            dpi_bits: dpi.to_bits(),
        })
    }

    pub fn drop_gpu(&mut self) {
        self.art_cache.clear();
        self.gpu = None;
    }

    fn art_bitmap(
        &mut self,
        ctx: &ID2D1DeviceContext,
        art_key: &str,
        art: &DecodedArt,
    ) -> Option<ID2D1Bitmap> {
        if let Some(bmp) = self.art_cache.get(art_key) {
            return Some(bmp.clone());
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let bmp: ID2D1Bitmap = unsafe {
            ctx.CreateBitmap(
                D2D_SIZE_U {
                    width: art.width,
                    height: art.height,
                },
                Some(art.pbgra.as_ptr() as *const c_void),
                art.width * 4,
                &props,
            )
            .ok()?
            .into()
        };
        if self.art_cache.len() >= 12 {
            self.art_cache.clear();
        }
        self.art_cache.insert(art_key.to_string(), bmp.clone());
        Some(bmp)
    }

    /// Builds the morphing notch silhouette geometry in DIPs (Windows 11 Fluent style):
    /// - Standalone (`!floating`): crisp 90° top edge flush at `y = 0` with standard 8 DIP rounded
    ///   bottom corners (no macOS concave shoulders).
    /// - Floating (`floating`): standard 8 DIP rounded rectangle below the bar.
    fn build_notch_shape(
        &self,
        rect: D2D_RECT_F,
        floating: bool,
    ) -> Option<ID2D1Geometry> {
        let w = (rect.right - rect.left).max(1.0);
        let h = (rect.bottom - rect.top).max(1.0);
        unsafe {
            if floating {
                let r = 8.0f32.min(h * 0.45).min(w * 0.25);
                let rr = D2D1_ROUNDED_RECT {
                    rect,
                    radiusX: r,
                    radiusY: r,
                };
                return self
                    .d2d_factory
                    .CreateRoundedRectangleGeometry(&rr)
                    .ok()
                    .and_then(|g| g.cast().ok());
            }

            let r = 8.0f32.min(h * 0.45).min(w * 0.25);
            let x0 = rect.left;
            let x1 = rect.right;
            let y0 = rect.top;
            let y1 = rect.bottom;
            let k = 0.5522848f32;

            let path = self.d2d_factory.CreatePathGeometry().ok()?;
            let sink = path.Open().ok()?;
            sink.BeginFigure(Vector2 { X: x0, Y: y0 }, D2D1_FIGURE_BEGIN_FILLED);
            // Crisp flush top edge
            sink.AddLine(Vector2 { X: x1, Y: y0 });
            // Crisp vertical right side down to bottom-right 8 DIP corner
            sink.AddLine(Vector2 { X: x1, Y: y1 - r });
            if r > 0.5 {
                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: Vector2 { X: x1, Y: y1 - r * (1.0 - k) },
                    point2: Vector2 { X: x1 - r * (1.0 - k), Y: y1 },
                    point3: Vector2 { X: x1 - r, Y: y1 },
                });
            }
            // Bottom edge
            sink.AddLine(Vector2 { X: x0 + r, Y: y1 });
            // Bottom-left 8 DIP corner
            if r > 0.5 {
                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: Vector2 { X: x0 + r * (1.0 - k), Y: y1 },
                    point2: Vector2 { X: x0, Y: y1 - r * (1.0 - k) },
                    point3: Vector2 { X: x0, Y: y1 - r },
                });
            }
            // Crisp vertical left side up to top-left
            sink.AddLine(Vector2 { X: x0, Y: y0 });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close().ok()?;
            path.cast().ok()
        }
    }
}

pub struct RenderInput<'a> {
    pub hwnd: HWND,
    pub canvas_w_dip: f32,
    pub canvas_h_dip: f32,
    pub scale: f32,
    pub floating: bool,
    pub mode: DisplayMode,
    pub cur_w: f32,
    pub cur_h: f32,
    pub content_alpha: f32,
    pub tab_indicator_x: f32,
    pub smooth_lyrics_idx: f32,
    pub smooth_ram: f32,
    pub smooth_cpu: f32,
    pub smooth_gpu: Option<f32>,
    pub theme: ResolvedTheme,
    pub cfg: &'a NotchConfig,
    pub weather: Option<&'a WeatherInfo>,
    pub media: Option<&'a MediaInfo>,
    pub lyrics: &'a LyricsSnapshot,
    pub show_lyrics: bool,
    pub pin_lyrics: bool,
    pub lyrics_scroll: i32,
    pub viz: AudioVizFrame,
    pub stats: &'a StatsBundle,
    pub osd: Option<WorkspaceOsdPayload>,
    pub cal_month_offset: i32,
    pub hover_pos: Option<(f32, f32)>,
}

pub struct RenderOutput {
    pub hits: Vec<HitTarget>,
    pub media_seek_rect: Option<D2D_RECT_F>,
    pub lyrics_rect: Option<D2D_RECT_F>,
}

fn brush(ctx: &ID2D1DeviceContext, color: D2D1_COLOR_F) -> Option<ID2D1SolidColorBrush> {
    unsafe { ctx.CreateSolidColorBrush(&color, None).ok() }
}

fn draw_text(
    ctx: &ID2D1DeviceContext,
    text: &str,
    fmt: Option<&IDWriteTextFormat>,
    rect: D2D_RECT_F,
    color: D2D1_COLOR_F,
) {
    let Some(fmt) = fmt else {
        return;
    };
    let Some(br) = brush(ctx, color) else {
        return;
    };
    let wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        ctx.DrawText(
            &wide,
            fmt,
            &rect,
            &br,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            Default::default(),
        );
    }
}

fn fill_round_rect(
    ctx: &ID2D1DeviceContext,
    rect: D2D_RECT_F,
    radius: f32,
    color: D2D1_COLOR_F,
) {
    let Some(br) = brush(ctx, color) else {
        return;
    };
    let rr = D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    };
    unsafe { ctx.FillRoundedRectangle(&rr, &br) };
}

fn stroke_round_rect(
    ctx: &ID2D1DeviceContext,
    rect: D2D_RECT_F,
    radius: f32,
    color: D2D1_COLOR_F,
    width: f32,
) {
    let Some(br) = brush(ctx, color) else {
        return;
    };
    let rr = D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    };
    unsafe { ctx.DrawRoundedRectangle(&rr, &br, width, None) };
}

fn draw_card(
    ctx: &ID2D1DeviceContext,
    rect: D2D_RECT_F,
    radius: f32,
    pal: &Palette,
    alpha: f32,
    highlight: bool,
) {
    fill_round_rect(
        ctx,
        rect,
        radius,
        mul_a(if highlight { pal.card_alt } else { pal.card }, alpha),
    );
    stroke_round_rect(ctx, rect, radius, mul_a(pal.border, alpha), 1.0);
}

fn contains(rect: D2D_RECT_F, pt: Option<(f32, f32)>) -> bool {
    let Some((x, y)) = pt else {
        return false;
    };
    x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom
}

fn draw_gauge(
    factory: &ID2D1Factory1,
    ctx: &ID2D1DeviceContext,
    cx: f32,
    cy: f32,
    radius: f32,
    stroke_w: f32,
    pct: Option<f32>,
    label: &str,
    pal: &Palette,
    alpha: f32,
    ren: &DcompRenderer,
) {
    if let (Some(track_br), Some(acc_br)) = (
        brush(ctx, mul_a(pal.track, alpha)),
        brush(ctx, mul_a(pal.accent, alpha)),
    ) {
        unsafe {
            let ellipse = D2D1_ELLIPSE {
                point: Vector2 { X: cx, Y: cy },
                radiusX: radius,
                radiusY: radius,
            };
            ctx.DrawEllipse(&ellipse, &track_br, stroke_w, None);

            if let Some(val) = pct {
                let frac = (val / 100.0).clamp(0.01, 0.995);
                let start_angle = -std::f32::consts::FRAC_PI_2;
                let sweep = frac * 2.0 * std::f32::consts::PI;
                let end_angle = start_angle + sweep;

                let p0 = Vector2 {
                    X: cx + radius * start_angle.cos(),
                    Y: cy + radius * start_angle.sin(),
                };
                let p1 = Vector2 {
                    X: cx + radius * end_angle.cos(),
                    Y: cy + radius * end_angle.sin(),
                };

                if let Ok(geom) = factory.CreatePathGeometry() {
                    if let Ok(sink) = geom.Open() {
                        sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_HOLLOW);
                        sink.AddArc(&D2D1_ARC_SEGMENT {
                            point: p1,
                            size: D2D_SIZE_F {
                                width: radius,
                                height: radius,
                            },
                            rotationAngle: 0.0,
                            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                            arcSize: if sweep > std::f32::consts::PI {
                                D2D1_ARC_SIZE_LARGE
                            } else {
                                D2D1_ARC_SIZE_SMALL
                            },
                        });
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        let _ = sink.Close();
                        ctx.DrawGeometry(&geom, &acc_br, stroke_w, None);
                    }
                }
            }
        }
    }

    let val_txt = match pct {
        Some(v) => format!("{}%", v.round() as i32),
        None => "—".to_string(),
    };
    draw_text(
        ctx,
        &val_txt,
        ren.fmt_small_center.as_ref(),
        D2D_RECT_F {
            left: cx - radius,
            top: cy - 10.0,
            right: cx + radius,
            bottom: cy + 10.0,
        },
        mul_a(pal.text, alpha),
    );
    draw_text(
        ctx,
        label,
        ren.fmt_small_center.as_ref(),
        D2D_RECT_F {
            left: cx - radius - 8.0,
            top: cy + radius + 3.0,
            right: cx + radius + 8.0,
            bottom: cy + radius + 19.0,
        },
        mul_a(pal.subtext, alpha),
    );
}

fn draw_sparkline(
    factory: &ID2D1Factory1,
    ctx: &ID2D1DeviceContext,
    rect: D2D_RECT_F,
    values: &[f32],
    max_val: f32,
    stroke_col: D2D1_COLOR_F,
    fill_col: D2D1_COLOR_F,
    dashed: bool,
) {
    if values.len() < 2 {
        return;
    }
    let w = (rect.right - rect.left).max(1.0);
    let h = (rect.bottom - rect.top).max(1.0);
    let safe_max = max_val.max(1.0);

    let pts: Vec<Vector2> = values
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let x = rect.left + (i as f32 / (values.len() - 1) as f32) * w;
            let ratio = (v / safe_max).clamp(0.0, 1.0);
            let y = rect.bottom - 2.0 - ratio * (h - 6.0);
            Vector2 { X: x, Y: y }
        })
        .collect();

    unsafe {
        if !dashed {
            if let (Ok(fill_geom), Some(fill_br)) =
                (factory.CreatePathGeometry(), brush(ctx, fill_col))
            {
                if let Ok(sink) = fill_geom.Open() {
                    sink.BeginFigure(
                        Vector2 {
                            X: rect.left,
                            Y: rect.bottom,
                        },
                        D2D1_FIGURE_BEGIN_FILLED,
                    );
                    for p in &pts {
                        sink.AddLine(*p);
                    }
                    sink.AddLine(Vector2 {
                        X: rect.right,
                        Y: rect.bottom,
                    });
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    let _ = sink.Close();
                    ctx.FillGeometry(&fill_geom, &fill_br, None);
                }
            }
        }

        if let (Ok(line_geom), Some(line_br)) =
            (factory.CreatePathGeometry(), brush(ctx, stroke_col))
        {
            if let Ok(sink) = line_geom.Open() {
                sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
                for p in &pts[1..] {
                    sink.AddLine(*p);
                }
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                let _ = sink.Close();
                ctx.DrawGeometry(&line_geom, &line_br, if dashed { 1.3 } else { 1.8 }, None);
            }
        }
    }
}

pub fn fmt_ms(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

pub fn fmt_gib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

pub fn fmt_mem(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else {
        format!("{} MB", bytes / (1024 * 1024))
    }
}

pub fn fmt_rate(bps: u64) -> String {
    if bps < 1024 {
        format!("{bps} B/s")
    } else if bps < 1024 * 1024 {
        let kb = bps as f64 / 1024.0;
        if kb >= 100.0 {
            format!("{:.0} KB/s", kb)
        } else {
            format!("{:.1} KB/s", kb)
        }
    } else {
        format!("{:.1} MB/s", bps as f64 / (1024.0 * 1024.0))
    }
}

// ---------- Pure-Rust Gregorian calendar helpers ----------

pub fn is_leap_year(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

pub fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(y) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// 0 = Sunday .. 6 = Saturday (Sakamoto's algorithm).
pub fn first_weekday(y: i32, m: u32) -> u32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let yy = if m < 3 { y - 1 } else { y };
    let idx = (m as usize).saturating_sub(1).min(11);
    ((yy + yy / 4 - yy / 100 + yy / 400 + T[idx] + 1).rem_euclid(7)) as u32
}

pub fn shift_month(year: i32, month: u32, offset: i32) -> (i32, u32) {
    let total = year * 12 + (month as i32 - 1) + offset;
    let y = total.div_euclid(12);
    let m = (total.rem_euclid(12) + 1) as u32;
    (y, m)
}

fn month_name(m: u32) -> &'static str {
    match m {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "",
    }
}

fn weekday_name(dow: u16) -> &'static str {
    match dow {
        0 => "Sunday",
        1 => "Monday",
        2 => "Tuesday",
        3 => "Wednesday",
        4 => "Thursday",
        5 => "Friday",
        6 => "Saturday",
        _ => "",
    }
}

fn weekday_short(dow: u16) -> &'static str {
    match dow {
        0 => "Sun",
        1 => "Mon",
        2 => "Tue",
        3 => "Wed",
        4 => "Thu",
        5 => "Fri",
        6 => "Sat",
        _ => "",
    }
}

fn month_short(m: u32) -> &'static str {
    match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "",
    }
}

fn format_clock(st: windows::Win32::Foundation::SYSTEMTIME, clock_24h: bool) -> String {
    if clock_24h {
        format!("{:02}:{:02}", st.wHour, st.wMinute)
    } else {
        let h12 = match st.wHour % 12 {
            0 => 12,
            v => v,
        };
        let ampm = if st.wHour < 12 { "AM" } else { "PM" };
        format!("{h12:02}:{:02} {ampm}", st.wMinute)
    }
}

pub fn notch_rect_dip(
    canvas_w_dip: f32,
    cur_w: f32,
    cur_h: f32,
    floating: bool,
) -> D2D_RECT_F {
    let x0 = (canvas_w_dip - cur_w) * 0.5;
    let y0 = if floating { FLOAT_MARGIN_DIP } else { 0.0 };
    D2D_RECT_F {
        left: x0,
        top: y0,
        right: x0 + cur_w,
        bottom: y0 + cur_h,
    }
}

pub fn render(ren: &mut DcompRenderer, input: &RenderInput<'_>) -> RenderOutput {
    let mut out = RenderOutput {
        hits: Vec::new(),
        media_seek_rect: None,
        lyrics_rect: None,
    };

    let px_w = (input.canvas_w_dip * input.scale).round().max(1.0) as u32;
    let px_h = (input.canvas_h_dip * input.scale).round().max(1.0) as u32;
    if !ren.ensure_gpu(input.hwnd, px_w, px_h, input.scale) {
        return out;
    }

    let ctx = ren.gpu.as_ref().unwrap().ctx.clone();
    let swap = ren.gpu.as_ref().unwrap().swap.clone();
    let pal = make_palette(input.theme);

    unsafe {
        ctx.BeginDraw();
        ctx.Clear(Some(&c(0.0, 0.0, 0.0, 0.0)));
    }

    if input.cur_h >= 1.5 && input.cur_w >= 8.0 {
        let rect = notch_rect_dip(input.canvas_w_dip, input.cur_w, input.cur_h, input.floating);
        if let Some(shape) = ren.build_notch_shape(rect, input.floating) {
            // 1. Draw shell surface + subtle hairline border
            if let Some(shell_br) = brush(&ctx, pal.shell) {
                unsafe { ctx.FillGeometry(&shape, &shell_br, None) };
            }
            if let Some(rim_br) = brush(&ctx, pal.shell_border) {
                unsafe { ctx.DrawGeometry(&shape, &rim_br, 1.0, None) };
            }

            // 2. Clip interior content to live morphing notch silhouette
            let alpha = input.content_alpha.clamp(0.0, 1.0);
            if alpha > 0.02 {
                let layer_params = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: input.canvas_w_dip,
                        bottom: input.canvas_h_dip,
                    },
                    geometricMask: ManuallyDrop::new(Some(shape.clone())),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: Matrix3x2::identity(),
                    opacity: alpha,
                    opacityBrush: ManuallyDrop::new(None),
                    layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                };
                unsafe {
                    ctx.PushLayer(&layer_params, None);
                }

                match input.mode {
                    DisplayMode::Hidden => {}
                    DisplayMode::Compact => {
                        render_compact(ren, &ctx, input, &pal, rect, &mut out);
                    }
                    DisplayMode::WorkspaceOsd => {
                        render_workspace_osd(ren, &ctx, input, &pal, rect);
                    }
                    DisplayMode::PinnedLyrics => {
                        render_pinned_lyrics(ren, &ctx, input, &pal, rect, &mut out);
                    }
                    DisplayMode::Panel(tab) => {
                        render_panel(ren, &ctx, input, &pal, tab, rect, &mut out);
                    }
                }

                unsafe {
                    ctx.PopLayer();
                    // Explicitly drop the ManuallyDrop<Option<ID2D1Geometry>> held by layer_params
                    let mut mask = layer_params.geometricMask;
                    ManuallyDrop::drop(&mut mask);
                }
            }
        }
    }

    let end_res = unsafe { ctx.EndDraw(None, None) };
    let present_res = unsafe { swap.Present(1, DXGI_PRESENT(0)) };
    if end_res.is_err() || present_res.is_err() {
        ren.drop_gpu();
    }
    out
}

fn render_workspace_osd(
    ren: &DcompRenderer,
    ctx: &ID2D1DeviceContext,
    input: &RenderInput<'_>,
    pal: &Palette,
    rect: D2D_RECT_F,
) {
    let osd = input.osd.unwrap_or(WorkspaceOsdPayload {
        active: 0,
        active_1based: 1,
        total: 1,
        dots: true,
    });
    let w = rect.right - rect.left;
    let pad_x = 14.0;
    let text_w = if osd.dots && osd.total > 1 {
        w * 0.52
    } else {
        w - pad_x * 2.0
    };
    let label = format!("Workspace {}", osd.active_1based);
    draw_text(
        ctx,
        &label,
        if osd.dots && osd.total > 1 {
            ren.fmt_title.as_ref()
        } else {
            ren.fmt_title_center.as_ref()
        },
        D2D_RECT_F {
            left: rect.left + pad_x,
            top: rect.top,
            right: rect.left + pad_x + text_w,
            bottom: rect.bottom,
        },
        pal.text,
    );

    if osd.dots && osd.total > 1 {
        let dots = osd.total.min(9);
        let dot_r = 3.2;
        let active_w = 14.0;
        let gap = 5.0;
        let total_dots_w = active_w + ((dots - 1) as f32) * (dot_r * 2.0 + gap);
        let mut x = rect.right - pad_x - total_dots_w;
        let cy = (rect.top + rect.bottom) * 0.5;
        for i in 0..dots {
            let is_active = i == osd.active;
            let dw = if is_active { active_w } else { dot_r * 2.0 };
            fill_round_rect(
                ctx,
                D2D_RECT_F {
                    left: x,
                    top: cy - dot_r,
                    right: x + dw,
                    bottom: cy + dot_r,
                },
                dot_r,
                if is_active { pal.accent } else { pal.track },
            );
            x += dw + gap;
        }
    }
}

fn render_pinned_lyrics(
    ren: &DcompRenderer,
    ctx: &ID2D1DeviceContext,
    input: &RenderInput<'_>,
    pal: &Palette,
    rect: D2D_RECT_F,
    out: &mut RenderOutput,
) {
    let text = current_lyric_line(input.media, input.lyrics);
    let icon_rect = D2D_RECT_F {
        left: rect.left + 10.0,
        top: rect.top,
        right: rect.left + 34.0,
        bottom: rect.bottom,
    };
    draw_text(ctx, "\u{EC4F}", ren.fmt_glyph.as_ref(), icon_rect, pal.accent);

    let unpin_rect = D2D_RECT_F {
        left: rect.right - 34.0,
        top: rect.top + 4.0,
        right: rect.right - 6.0,
        bottom: rect.bottom - 4.0,
    };
    if contains(unpin_rect, input.hover_pos) {
        fill_round_rect(ctx, unpin_rect, 6.0, pal.pill_bg);
    }
    draw_text(ctx, "\u{E711}", ren.fmt_glyph.as_ref(), unpin_rect, pal.subtext);
    out.hits.push(HitTarget {
        rect: unpin_rect,
        action: HitAction::UnpinLyrics,
    });

    draw_text(
        ctx,
        &text,
        ren.fmt_body_center.as_ref(),
        D2D_RECT_F {
            left: rect.left + 34.0,
            top: rect.top,
            right: rect.right - 36.0,
            bottom: rect.bottom,
        },
        pal.text,
    );
}

fn render_compact(
    ren: &mut DcompRenderer,
    ctx: &ID2D1DeviceContext,
    input: &RenderInput<'_>,
    pal: &Palette,
    rect: D2D_RECT_F,
    out: &mut RenderOutput,
) {
    let st = unsafe { GetLocalTime() };
    let time_str = format_clock(st, input.cfg.clock_24h);
    let playing_media = input.media.filter(|m| m.playing);

    if let Some(m) = playing_media {
        let art_sz = 24.0;
        let cy = (rect.top + rect.bottom) * 0.5;
        let art_rect = D2D_RECT_F {
            left: rect.left + 12.0,
            top: cy - art_sz * 0.5,
            right: rect.left + 12.0 + art_sz,
            bottom: cy + art_sz * 0.5,
        };
        draw_album_art(ren, ctx, art_rect, 6.0, m, pal);
        out.hits.push(HitTarget {
            rect: D2D_RECT_F {
                left: rect.left,
                top: rect.top,
                right: art_rect.right + 6.0,
                bottom: rect.bottom,
            },
            action: HitAction::CompactExpandMedia,
        });

        let time_w = if input.cfg.clock_24h { 52.0 } else { 70.0 };
        let time_rect = D2D_RECT_F {
            left: rect.right - time_w - 10.0,
            top: rect.top,
            right: rect.right - 10.0,
            bottom: rect.bottom,
        };
        draw_text(ctx, &time_str, ren.fmt_title_center.as_ref(), time_rect, pal.text);
        out.hits.push(HitTarget {
            rect: D2D_RECT_F {
                left: time_rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            },
            action: HitAction::CompactExpandLast,
        });

        let viz_rect = D2D_RECT_F {
            left: art_rect.right + 10.0,
            top: cy - 9.0,
            right: time_rect.left - 10.0,
            bottom: cy + 9.0,
        };
        draw_visualizer_bars(ctx, viz_rect, &input.viz.bands[..16], pal.accent);
        out.hits.push(HitTarget {
            rect: D2D_RECT_F {
                left: viz_rect.left - 4.0,
                top: rect.top,
                right: viz_rect.right + 4.0,
                bottom: rect.bottom,
            },
            action: HitAction::CompactOpenLyrics,
        });
    } else {
        let label = format!(
            "{time_str}  ·  {}, {} {}",
            weekday_short(st.wDayOfWeek),
            month_short(st.wMonth as u32),
            st.wDay
        );
        let full_rect = D2D_RECT_F {
            left: rect.left + 8.0,
            top: rect.top,
            right: rect.right - 8.0,
            bottom: rect.bottom,
        };
        draw_text(ctx, &label, ren.fmt_title_center.as_ref(), full_rect, pal.text);
        out.hits.push(HitTarget {
            rect,
            action: HitAction::CompactExpandLast,
        });
    }
}

fn current_lyric_line(media: Option<&MediaInfo>, lyrics: &LyricsSnapshot) -> String {
    let Some(m) = media else {
        return "No media playing".to_string();
    };
    if let LyricsResult::Synced(ref lines) = lyrics.data {
        if let Some(idx) = active_lyric_index(lines, m.position_ms) {
            return lines[idx].text.clone();
        }
    }
    if m.artist.is_empty() {
        m.title.clone()
    } else {
        format!("{} — {}", m.title, m.artist)
    }
}

fn render_panel(
    ren: &mut DcompRenderer,
    ctx: &ID2D1DeviceContext,
    input: &RenderInput<'_>,
    pal: &Palette,
    tab: NotchTab,
    rect: D2D_RECT_F,
    out: &mut RenderOutput,
) {
    let pad = 14.0;
    let w = rect.right - rect.left;
    let top_off = rect.top;
    let top_h = top_off + 38.0;

    let tabs = [
        (NotchTab::Dashboard, "Dashboard", "\u{F246}"),
        (NotchTab::Media, "Media", "\u{EC4F}"),
        (NotchTab::System, "System", "\u{E9D9}"),
    ];
    let tab_w = 110.0;
    let tab_gap = 8.0;
    let total_tabs_w = tabs.len() as f32 * tab_w + (tabs.len() - 1) as f32 * tab_gap;
    let start_tx = rect.left + (w - total_tabs_w) * 0.5;

    // Smoothly gliding active tab pill (crisp Windows 11 4 DIP radius)
    let ind_x = start_tx + input.tab_indicator_x * (tab_w + tab_gap);
    let ind_rect = D2D_RECT_F {
        left: ind_x,
        top: top_off + 8.0,
        right: ind_x + tab_w,
        bottom: top_h,
    };
    fill_round_rect(ctx, ind_rect, 4.0, pal.accent_soft);
    stroke_round_rect(ctx, ind_rect, 4.0, pal.accent, 1.0);

    let mut tx = start_tx;
    for (t_id, label, glyph) in tabs {
        let tr = D2D_RECT_F {
            left: tx,
            top: top_off + 8.0,
            right: tx + tab_w,
            bottom: top_h,
        };
        let active = tab == t_id;
        if !active && contains(tr, input.hover_pos) {
            fill_round_rect(ctx, tr, 4.0, pal.pill_bg);
        }
        draw_text(
            ctx,
            glyph,
            ren.fmt_glyph.as_ref(),
            D2D_RECT_F {
                left: tr.left + 8.0,
                top: tr.top,
                right: tr.left + 28.0,
                bottom: tr.bottom,
            },
            if active { pal.accent } else { pal.subtext },
        );
        draw_text(
            ctx,
            label,
            ren.fmt_body.as_ref(),
            D2D_RECT_F {
                left: tr.left + 30.0,
                top: tr.top,
                right: tr.right - 6.0,
                bottom: tr.bottom,
            },
            if active { pal.text } else { pal.subtext },
        );
        out.hits.push(HitTarget {
            rect: tr,
            action: HitAction::Tab(t_id),
        });
        tx += tab_w + tab_gap;
    }

    // Settings gear button (top right)
    let gear_rect = D2D_RECT_F {
        left: rect.right - pad - 30.0,
        top: top_off + 8.0,
        right: rect.right - pad,
        bottom: top_h,
    };
    if contains(gear_rect, input.hover_pos) {
        fill_round_rect(ctx, gear_rect, 8.0, pal.pill_bg);
    }
    draw_text(ctx, "\u{E713}", ren.fmt_glyph.as_ref(), gear_rect, pal.subtext);
    out.hits.push(HitTarget {
        rect: gear_rect,
        action: HitAction::OpenSettings,
    });

    let body = D2D_RECT_F {
        left: rect.left + pad,
        top: top_h + 10.0,
        right: rect.right - pad,
        bottom: rect.bottom - pad,
    };

    match tab {
        NotchTab::Dashboard => render_dashboard(ren, ctx, input, pal, body, out),
        NotchTab::Media => render_media(ren, ctx, input, pal, body, out),
        NotchTab::System => render_system(ren, ctx, input, pal, body),
    }
}

fn render_dashboard(
    ren: &mut DcompRenderer,
    ctx: &ID2D1DeviceContext,
    input: &RenderInput<'_>,
    pal: &Palette,
    body: D2D_RECT_F,
    out: &mut RenderOutput,
) {
    let gap = 10.0;
    let has_media = input.media.is_some();
    let total_w = body.right - body.left;

    let left_w = 216.0;
    let right_w = if has_media { 226.0 } else { 0.0 };
    let cal_w = total_w - left_w - if has_media { right_w + gap * 2.0 } else { gap };

    // Clock card
    let clock_rect = D2D_RECT_F {
        left: body.left,
        top: body.top,
        right: body.left + left_w,
        bottom: body.top + 64.0,
    };
    draw_card(ctx, clock_rect, 6.0, pal, 1.0, false);

    let st = unsafe { GetLocalTime() };
    let time_str = format_clock(st, input.cfg.clock_24h);
    let date_str = format!(
        "{}, {} {}",
        weekday_name(st.wDayOfWeek),
        month_name(st.wMonth as u32),
        st.wDay
    );
    draw_text(
        ctx,
        &time_str,
        ren.fmt_clock.as_ref(),
        D2D_RECT_F {
            left: clock_rect.left + 12.0,
            top: clock_rect.top + 4.0,
            right: clock_rect.right - 12.0,
            bottom: clock_rect.top + 40.0,
        },
        pal.text,
    );
    draw_text(
        ctx,
        &date_str,
        ren.fmt_small.as_ref(),
        D2D_RECT_F {
            left: clock_rect.left + 13.0,
            top: clock_rect.top + 38.0,
            right: clock_rect.right - 12.0,
            bottom: clock_rect.bottom - 6.0,
        },
        pal.subtext,
    );

    // Weather card
    let weather_rect = D2D_RECT_F {
        left: body.left,
        top: clock_rect.bottom + gap,
        right: body.left + left_w,
        bottom: clock_rect.bottom + gap + 66.0,
    };
    draw_card(ctx, weather_rect, 6.0, pal, 1.0, false);
    if let Some(w_info) = input.weather {
        draw_text(
            ctx,
            &w_info.glyph,
            ren.fmt_glyph_lg.as_ref(),
            D2D_RECT_F {
                left: weather_rect.left + 10.0,
                top: weather_rect.top,
                right: weather_rect.left + 54.0,
                bottom: weather_rect.bottom,
            },
            pal.accent,
        );
        draw_text(
            ctx,
            &format!("{} · {}", w_info.display_temp(&input.cfg.weather_unit), w_info.city),
            ren.fmt_title.as_ref(),
            D2D_RECT_F {
                left: weather_rect.left + 56.0,
                top: weather_rect.top + 10.0,
                right: weather_rect.right - 10.0,
                bottom: weather_rect.top + 34.0,
            },
            pal.text,
        );
        draw_text(
            ctx,
            &w_info.label,
            ren.fmt_small.as_ref(),
            D2D_RECT_F {
                left: weather_rect.left + 56.0,
                top: weather_rect.top + 34.0,
                right: weather_rect.right - 10.0,
                bottom: weather_rect.bottom - 10.0,
            },
            pal.subtext,
        );
    } else {
        draw_text(
            ctx,
            "Loading weather…",
            ren.fmt_small_center.as_ref(),
            weather_rect,
            pal.subtext,
        );
    }

    // Gauges card (smoothly animated arcs)
    let gauges_rect = D2D_RECT_F {
        left: body.left,
        top: weather_rect.bottom + gap,
        right: body.left + left_w,
        bottom: body.bottom,
    };
    draw_card(ctx, gauges_rect, 6.0, pal, 1.0, false);
    let ram_pct = (input.stats.stats.mem_total > 0).then_some(input.smooth_ram);
    let cpu_pct = Some(input.smooth_cpu);
    let gpu_pct = input.smooth_gpu;
    let cy = gauges_rect.top + (gauges_rect.bottom - gauges_rect.top) * 0.43;
    let g_step = left_w / 3.0;
    let r = 21.0;
    draw_gauge(&ren.d2d_factory, ctx, gauges_rect.left + g_step * 0.5, cy, r, 4.5, ram_pct, "RAM", pal, 1.0, ren);
    draw_gauge(&ren.d2d_factory, ctx, gauges_rect.left + g_step * 1.5, cy, r, 4.5, cpu_pct, "CPU", pal, 1.0, ren);
    draw_gauge(&ren.d2d_factory, ctx, gauges_rect.left + g_step * 2.5, cy, r, 4.5, gpu_pct, "GPU", pal, 1.0, ren);

    // Calendar card
    let cal_rect = D2D_RECT_F {
        left: body.left + left_w + gap,
        top: body.top,
        right: body.left + left_w + gap + cal_w,
        bottom: body.bottom,
    };
    draw_card(ctx, cal_rect, 6.0, pal, 1.0, false);
    let (vy, vm) = shift_month(st.wYear as i32, st.wMonth as u32, input.cal_month_offset);
    let is_cur_month = vy == st.wYear as i32 && vm == st.wMonth as u32;

    let nav_y1 = cal_rect.top + 8.0;
    let nav_y2 = cal_rect.top + 34.0;
    let prev_btn = D2D_RECT_F {
        left: cal_rect.left + 10.0,
        top: nav_y1,
        right: cal_rect.left + 36.0,
        bottom: nav_y2,
    };
    let next_btn = D2D_RECT_F {
        left: cal_rect.right - 36.0,
        top: nav_y1,
        right: cal_rect.right - 10.0,
        bottom: nav_y2,
    };
    let title_btn = D2D_RECT_F {
        left: prev_btn.right + 4.0,
        top: nav_y1,
        right: next_btn.left - 4.0,
        bottom: nav_y2,
    };
    if contains(prev_btn, input.hover_pos) {
        fill_round_rect(ctx, prev_btn, 6.0, pal.pill_bg);
    }
    if contains(next_btn, input.hover_pos) {
        fill_round_rect(ctx, next_btn, 6.0, pal.pill_bg);
    }
    if contains(title_btn, input.hover_pos) && input.cal_month_offset != 0 {
        fill_round_rect(ctx, title_btn, 6.0, pal.pill_bg);
    }
    draw_text(ctx, "\u{E76B}", ren.fmt_glyph.as_ref(), prev_btn, pal.subtext);
    draw_text(ctx, "\u{E76C}", ren.fmt_glyph.as_ref(), next_btn, pal.subtext);
    draw_text(
        ctx,
        &format!("{} {vy}", month_name(vm)),
        ren.fmt_title_center.as_ref(),
        title_btn,
        pal.text,
    );
    out.hits.push(HitTarget { rect: prev_btn, action: HitAction::CalPrev });
    out.hits.push(HitTarget { rect: title_btn, action: HitAction::CalReset });
    out.hits.push(HitTarget { rect: next_btn, action: HitAction::CalNext });

    let grid_left = cal_rect.left + 10.0;
    let grid_right = cal_rect.right - 10.0;
    let cell_w = (grid_right - grid_left) / 7.0;
    let head_top = nav_y2 + 6.0;
    let head_bot = head_top + 20.0;
    let heads = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
    for (i, h_lbl) in heads.iter().enumerate() {
        let cell = D2D_RECT_F {
            left: grid_left + i as f32 * cell_w,
            top: head_top,
            right: grid_left + (i + 1) as f32 * cell_w,
            bottom: head_bot,
        };
        draw_text(
            ctx,
            h_lbl,
            ren.fmt_small_center.as_ref(),
            cell,
            if i == 0 { pal.sun } else { pal.subtext },
        );
    }

    let first_dow = first_weekday(vy, vm) as usize;
    let total_days = days_in_month(vy, vm);
    let rows = ((first_dow + total_days as usize) + 6) / 7;
    let row_h = ((cal_rect.bottom - 10.0 - head_bot) / rows.max(5) as f32).min(34.0);
    for d in 1..=total_days {
        let idx = first_dow + (d as usize - 1);
        let r_idx = idx / 7;
        let c_idx = idx % 7;
        let cell = D2D_RECT_F {
            left: grid_left + c_idx as f32 * cell_w + 2.0,
            top: head_bot + r_idx as f32 * row_h + 1.0,
            right: grid_left + (c_idx + 1) as f32 * cell_w - 2.0,
            bottom: head_bot + (r_idx + 1) as f32 * row_h - 1.0,
        };
        let is_today = is_cur_month && d == st.wDay as u32;
        if is_today {
            fill_round_rect(ctx, cell, 6.0, pal.accent);
        }
        draw_text(
            ctx,
            &d.to_string(),
            ren.fmt_small_center.as_ref(),
            cell,
            if is_today {
                c(1.0, 1.0, 1.0, 1.0)
            } else if c_idx == 0 {
                pal.sun
            } else {
                pal.text
            },
        );
    }

    // Mini Media card
    if let Some(m) = input.media {
        let mini_rect = D2D_RECT_F {
            left: cal_rect.right + gap,
            top: body.top,
            right: body.right,
            bottom: body.bottom,
        };
        draw_card(ctx, mini_rect, 6.0, pal, 1.0, contains(mini_rect, input.hover_pos));

        let art_size = 76.0;
        let art_rect = D2D_RECT_F {
            left: mini_rect.left + (right_w - art_size) * 0.5,
            top: mini_rect.top + 14.0,
            right: mini_rect.left + (right_w + art_size) * 0.5,
            bottom: mini_rect.top + 14.0 + art_size,
        };
        draw_album_art(ren, ctx, art_rect, 10.0, m, pal);
        out.hits.push(HitTarget {
            rect: art_rect,
            action: HitAction::MiniOpenMedia,
        });

        if input.cfg.visualizer_enabled {
            let viz_top = art_rect.bottom + 8.0;
            draw_visualizer_bars(
                ctx,
                D2D_RECT_F {
                    left: mini_rect.left + 16.0,
                    top: viz_top,
                    right: mini_rect.right - 16.0,
                    bottom: viz_top + 24.0,
                },
                &input.viz.bands[..16],
                pal.accent,
            );
        }

        let title_rect = D2D_RECT_F {
            left: mini_rect.left + 12.0,
            top: art_rect.bottom + 36.0,
            right: mini_rect.right - 12.0,
            bottom: art_rect.bottom + 56.0,
        };
        let artist_rect = D2D_RECT_F {
            left: mini_rect.left + 12.0,
            top: title_rect.bottom,
            right: mini_rect.right - 12.0,
            bottom: title_rect.bottom + 18.0,
        };
        draw_text(ctx, &m.title, ren.fmt_title_center.as_ref(), title_rect, pal.text);
        draw_text(ctx, &m.artist, ren.fmt_small_center.as_ref(), artist_rect, pal.subtext);
        out.hits.push(HitTarget {
            rect: D2D_RECT_F {
                left: title_rect.left,
                top: title_rect.top,
                right: title_rect.right,
                bottom: artist_rect.bottom,
            },
            action: HitAction::MiniOpenMedia,
        });

        let prog_rect = D2D_RECT_F {
            left: mini_rect.left + 16.0,
            top: artist_rect.bottom + 10.0,
            right: mini_rect.right - 16.0,
            bottom: artist_rect.bottom + 14.0,
        };
        fill_round_rect(ctx, prog_rect, 2.0, pal.track);
        if m.duration_ms > 0 {
            let frac = (m.position_ms as f32 / m.duration_ms as f32).clamp(0.0, 1.0);
            fill_round_rect(
                ctx,
                D2D_RECT_F {
                    right: prog_rect.left + (prog_rect.right - prog_rect.left) * frac,
                    ..prog_rect
                },
                2.0,
                pal.accent,
            );
        }

        let btn_y1 = mini_rect.bottom - 48.0;
        let btn_y2 = mini_rect.bottom - 12.0;
        let cx = mini_rect.left + right_w * 0.5;
        let btns = [
            (cx - 54.0, cx - 22.0, "\u{E892}", HitAction::MediaPrev, false),
            (
                cx - 18.0,
                cx + 18.0,
                if m.playing { "\u{E769}" } else { "\u{E768}" },
                HitAction::MediaToggle,
                true,
            ),
            (cx + 22.0, cx + 54.0, "\u{E893}", HitAction::MediaNext, false),
        ];
        for (l, r_x, glyph, act, primary) in btns {
            let br = D2D_RECT_F {
                left: l,
                top: btn_y1,
                right: r_x,
                bottom: btn_y2,
            };
            if primary {
                fill_round_rect(ctx, br, 16.0, pal.accent);
            } else if contains(br, input.hover_pos) {
                fill_round_rect(ctx, br, 8.0, pal.pill_bg);
            }
            draw_text(
                ctx,
                glyph,
                ren.fmt_glyph.as_ref(),
                br,
                if primary { c(1.0, 1.0, 1.0, 1.0) } else { pal.text },
            );
            out.hits.push(HitTarget { rect: br, action: act });
        }
    }
}

fn draw_album_art(
    ren: &mut DcompRenderer,
    ctx: &ID2D1DeviceContext,
    rect: D2D_RECT_F,
    radius: f32,
    m: &MediaInfo,
    pal: &Palette,
) {
    if let Some(ref art) = m.art {
        if let Some(bmp) = ren.art_bitmap(ctx, &m.art_key, art) {
            unsafe {
                ctx.DrawBitmap(
                    &bmp,
                    Some(&rect),
                    1.0,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    None,
                    None,
                );
            }
            stroke_round_rect(ctx, rect, radius, pal.border, 1.0);
            return;
        }
    }
    fill_round_rect(ctx, rect, radius, pal.card_alt);
    stroke_round_rect(ctx, rect, radius, pal.border, 1.0);
    draw_text(ctx, "\u{EC4F}", ren.fmt_glyph_lg.as_ref(), rect, pal.subtext);
}

fn draw_visualizer_bars(
    ctx: &ID2D1DeviceContext,
    rect: D2D_RECT_F,
    bands: &[f32],
    color: D2D1_COLOR_F,
) {
    if bands.is_empty() {
        return;
    }
    let w = (rect.right - rect.left).max(1.0);
    let h = (rect.bottom - rect.top).max(1.0);
    let gap = 3.0;
    let bar_w = ((w - gap * (bands.len() - 1) as f32) / bands.len() as f32).max(2.0);
    for (i, &val) in bands.iter().enumerate() {
        let x = rect.left + i as f32 * (bar_w + gap);
        let bh = (val.clamp(0.0, 1.0) * h).max(2.0);
        let br = D2D_RECT_F {
            left: x,
            top: rect.bottom - bh,
            right: x + bar_w,
            bottom: rect.bottom,
        };
        fill_round_rect(ctx, br, bar_w * 0.45, color);
    }
}

fn render_media(
    ren: &mut DcompRenderer,
    ctx: &ID2D1DeviceContext,
    input: &RenderInput<'_>,
    pal: &Palette,
    body: D2D_RECT_F,
    out: &mut RenderOutput,
) {
    draw_card(ctx, body, 6.0, pal, 1.0, false);

    let Some(m) = input.media else {
        draw_text(
            ctx,
            "No active media session. Play audio or video in Spotify, Edge, or another media app.",
            ren.fmt_body_center.as_ref(),
            body,
            pal.subtext,
        );
        return;
    };

    let lyrics_open = input.show_lyrics && input.cfg.lyrics_enabled;
    let left_rect = if lyrics_open {
        D2D_RECT_F {
            right: body.left + (body.right - body.left) * 0.56,
            ..body
        }
    } else {
        body
    };

    let art_size = 112.0;
    let art_rect = D2D_RECT_F {
        left: left_rect.left + 18.0,
        top: left_rect.top + 18.0,
        right: left_rect.left + 18.0 + art_size,
        bottom: left_rect.top + 18.0 + art_size,
    };
    draw_album_art(ren, ctx, art_rect, 12.0, m, pal);

    let info_left = art_rect.right + 16.0;
    let info_right = left_rect.right - 16.0;
    draw_text(
        ctx,
        &m.source,
        ren.fmt_small.as_ref(),
        D2D_RECT_F {
            left: info_left,
            top: art_rect.top + 4.0,
            right: info_right,
            bottom: art_rect.top + 22.0,
        },
        pal.accent,
    );
    draw_text(
        ctx,
        &m.title,
        ren.fmt_title.as_ref(),
        D2D_RECT_F {
            left: info_left,
            top: art_rect.top + 26.0,
            right: info_right,
            bottom: art_rect.top + 52.0,
        },
        pal.text,
    );
    draw_text(
        ctx,
        &m.artist,
        ren.fmt_body.as_ref(),
        D2D_RECT_F {
            left: info_left,
            top: art_rect.top + 54.0,
            right: info_right,
            bottom: art_rect.top + 76.0,
        },
        pal.subtext,
    );
    if !m.album.is_empty() {
        draw_text(
            ctx,
            &m.album,
            ren.fmt_small.as_ref(),
            D2D_RECT_F {
                left: info_left,
                top: art_rect.top + 78.0,
                right: info_right,
                bottom: art_rect.top + 98.0,
            },
            pal.subtext,
        );
    }

    // Seekable progress bar
    let prog_top = art_rect.bottom + 20.0;
    let prog_rect = D2D_RECT_F {
        left: left_rect.left + 18.0,
        top: prog_top,
        right: left_rect.right - 18.0,
        bottom: prog_top + 6.0,
    };
    let prog_hit = D2D_RECT_F {
        top: prog_rect.top - 8.0,
        bottom: prog_rect.bottom + 8.0,
        ..prog_rect
    };
    fill_round_rect(ctx, prog_rect, 3.0, pal.track);
    if m.duration_ms > 0 {
        let frac = (m.position_ms as f32 / m.duration_ms as f32).clamp(0.0, 1.0);
        fill_round_rect(
            ctx,
            D2D_RECT_F {
                right: prog_rect.left + (prog_rect.right - prog_rect.left) * frac,
                ..prog_rect
            },
            3.0,
            pal.accent,
        );
    }
    out.media_seek_rect = Some(prog_rect);
    out.hits.push(HitTarget {
        rect: prog_hit,
        action: HitAction::MediaSeek,
    });

    draw_text(
        ctx,
        &fmt_ms(m.position_ms),
        ren.fmt_small.as_ref(),
        D2D_RECT_F {
            left: prog_rect.left,
            top: prog_rect.bottom + 4.0,
            right: prog_rect.left + 80.0,
            bottom: prog_rect.bottom + 20.0,
        },
        pal.subtext,
    );
    draw_text(
        ctx,
        &fmt_ms(m.duration_ms),
        ren.fmt_small_right.as_ref(),
        D2D_RECT_F {
            left: prog_rect.right - 80.0,
            top: prog_rect.bottom + 4.0,
            right: prog_rect.right,
            bottom: prog_rect.bottom + 20.0,
        },
        pal.subtext,
    );

    let ctrl_y1 = prog_rect.bottom + 26.0;
    let ctrl_y2 = ctrl_y1 + 36.0;
    let center_x = (left_rect.left + left_rect.right) * 0.5;
    let repeat_glyph = if m.repeat == "track" { "\u{E8ED}" } else { "\u{E8EE}" };
    let ctrls = [
        (center_x - 134.0, center_x - 102.0, "\u{E8B1}", HitAction::MediaShuffle, m.shuffle, false),
        (center_x - 94.0, center_x - 60.0, "\u{E892}", HitAction::MediaPrev, false, false),
        (
            center_x - 52.0,
            center_x - 12.0,
            if m.playing { "\u{E769}" } else { "\u{E768}" },
            HitAction::MediaToggle,
            false,
            true,
        ),
        (center_x - 4.0, center_x + 30.0, "\u{E893}", HitAction::MediaNext, false, false),
        (center_x + 38.0, center_x + 70.0, repeat_glyph, HitAction::MediaRepeat, m.repeat != "off", false),
        (center_x + 78.0, center_x + 110.0, "\u{E8D2}", HitAction::LyricsToggle, lyrics_open, false),
        (center_x + 118.0, center_x + 150.0, "\u{E718}", HitAction::LyricsPinToggle, input.pin_lyrics, false),
    ];
    for (l, r_x, glyph, act, active, primary) in ctrls {
        let br = D2D_RECT_F {
            left: l,
            top: ctrl_y1,
            right: r_x,
            bottom: ctrl_y2,
        };
        if primary {
            fill_round_rect(ctx, br, 18.0, pal.accent);
        } else if active {
            fill_round_rect(ctx, br, 8.0, pal.accent_soft);
        } else if contains(br, input.hover_pos) {
            fill_round_rect(ctx, br, 8.0, pal.pill_bg);
        }
        draw_text(
            ctx,
            glyph,
            ren.fmt_glyph.as_ref(),
            br,
            if primary {
                c(1.0, 1.0, 1.0, 1.0)
            } else if active {
                pal.accent
            } else {
                pal.text
            },
        );
        out.hits.push(HitTarget { rect: br, action: act });
    }

    if lyrics_open {
        let lyr_rect = D2D_RECT_F {
            left: left_rect.right + 8.0,
            top: body.top + 10.0,
            right: body.right - 12.0,
            bottom: body.bottom - 10.0,
        };
        fill_round_rect(ctx, lyr_rect, 8.0, pal.card);
        out.lyrics_rect = Some(lyr_rect);

        match input.lyrics.status {
            LyricsStatus::Idle | LyricsStatus::Loading => {
                draw_text(
                    ctx,
                    "Searching lyrics…",
                    ren.fmt_small_center.as_ref(),
                    lyr_rect,
                    pal.subtext,
                );
            }
            LyricsStatus::Error => {
                draw_text(
                    ctx,
                    "Could not load lyrics (click to retry)",
                    ren.fmt_small_center.as_ref(),
                    lyr_rect,
                    pal.subtext,
                );
                out.hits.push(HitTarget {
                    rect: lyr_rect,
                    action: HitAction::LyricsRetry,
                });
            }
            LyricsStatus::Ready => match &input.lyrics.data {
                LyricsResult::Instrumental => {
                    draw_text(
                        ctx,
                        "♪ Instrumental",
                        ren.fmt_body_center.as_ref(),
                        lyr_rect,
                        pal.subtext,
                    );
                }
                LyricsResult::None => {
                    draw_text(
                        ctx,
                        "No lyrics found",
                        ren.fmt_small_center.as_ref(),
                        lyr_rect,
                        pal.subtext,
                    );
                }
                LyricsResult::Synced(lines) => {
                    let active_idx = active_lyric_index(lines, m.position_ms).unwrap_or(0);
                    let line_h = 28.0;
                    let mid_y = (lyr_rect.top + lyr_rect.bottom) * 0.5 - line_h * 0.5;
                    let anchor = input.smooth_lyrics_idx + input.lyrics_scroll as f32;
                    unsafe {
                        ctx.PushAxisAlignedClip(&lyr_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    }
                    for (idx, line) in lines.iter().enumerate() {
                        let y = mid_y + (idx as f32 - anchor) * line_h;
                        if y + line_h < lyr_rect.top || y > lyr_rect.bottom {
                            continue;
                        }
                        let dist = (idx as f32 - active_idx as f32).abs();
                        let line_alpha = (1.0 - dist * 0.22).clamp(0.28, 1.0);
                        let is_act = idx == active_idx;
                        let lr = D2D_RECT_F {
                            left: lyr_rect.left + 8.0,
                            top: y,
                            right: lyr_rect.right - 8.0,
                            bottom: y + line_h,
                        };
                        draw_text(
                            ctx,
                            &line.text,
                            if is_act {
                                ren.fmt_lyric_active.as_ref()
                            } else {
                                ren.fmt_small_center.as_ref()
                            },
                            lr,
                            mul_a(if is_act { pal.text } else { pal.subtext }, line_alpha),
                        );
                    }
                    unsafe {
                        ctx.PopAxisAlignedClip();
                    }
                }
                LyricsResult::Plain(lines) => {
                    let line_h = 22.0;
                    let visible = ((lyr_rect.bottom - lyr_rect.top) / line_h).floor() as usize;
                    let max_start = lines.len().saturating_sub(visible);
                    let start = (input.lyrics_scroll.max(0) as usize).min(max_start);
                    for slot in 0..visible {
                        let idx = start + slot;
                        if idx >= lines.len() {
                            break;
                        }
                        let lr = D2D_RECT_F {
                            left: lyr_rect.left + 8.0,
                            top: lyr_rect.top + 4.0 + slot as f32 * line_h,
                            right: lyr_rect.right - 8.0,
                            bottom: lyr_rect.top + 4.0 + (slot + 1) as f32 * line_h,
                        };
                        draw_text(ctx, &lines[idx], ren.fmt_small.as_ref(), lr, pal.text);
                    }
                }
            },
        }
    }
}

fn render_system(
    ren: &DcompRenderer,
    ctx: &ID2D1DeviceContext,
    input: &RenderInput<'_>,
    pal: &Palette,
    body: D2D_RECT_F,
) {
    let gap = 10.0;
    let total_w = body.right - body.left;
    let left_w = total_w * 0.58;
    let right_left = body.left + left_w + gap;

    let card_w = (left_w - gap) * 0.5;
    let card_h = 84.0;
    let stats = &input.stats.stats;
    let hist = &input.stats.history;

    let cpu_vals: Vec<f32> = hist.cpu.iter().copied().collect();
    let ram_vals: Vec<f32> = hist.ram.iter().copied().collect();
    let gpu_vals: Vec<f32> = hist.gpu.iter().copied().collect();
    let down_vals: Vec<f32> = hist.down.iter().copied().collect();
    let up_vals: Vec<f32> = hist.up.iter().copied().collect();

    let ram_pct = if stats.mem_total > 0 {
        (stats.mem_used as f64 / stats.mem_total as f64 * 100.0) as f32
    } else {
        0.0
    };

    let c0 = D2D_RECT_F {
        left: body.left,
        top: body.top,
        right: body.left + card_w,
        bottom: body.top + card_h,
    };
    let c1 = D2D_RECT_F {
        left: c0.right + gap,
        top: body.top,
        right: body.left + left_w,
        bottom: body.top + card_h,
    };
    let c2 = D2D_RECT_F {
        left: body.left,
        top: c0.bottom + gap,
        right: body.left + card_w,
        bottom: c0.bottom + gap + card_h,
    };
    let c3 = D2D_RECT_F {
        left: c2.right + gap,
        top: c0.bottom + gap,
        right: body.left + left_w,
        bottom: c0.bottom + gap + card_h,
    };

    render_metric_card(
        ren,
        ctx,
        c0,
        "CPU",
        None,
        &format!("{}%", stats.cpu_pct.round() as i32),
        &cpu_vals,
        100.0,
        pal,
    );
    render_metric_card(
        ren,
        ctx,
        c1,
        "RAM",
        Some(&format!("{} / {} GB", fmt_gib(stats.mem_used), fmt_gib(stats.mem_total))),
        &format!("{}%", ram_pct.round() as i32),
        &ram_vals,
        100.0,
        pal,
    );
    render_metric_card(
        ren,
        ctx,
        c2,
        "GPU",
        None,
        &stats
            .gpu_pct
            .map_or_else(|| "—".to_string(), |v| format!("{}%", v.round() as i32)),
        &gpu_vals,
        100.0,
        pal,
    );

    draw_card(ctx, c3, 6.0, pal, 1.0, false);
    draw_text(
        ctx,
        "Network",
        ren.fmt_title.as_ref(),
        D2D_RECT_F {
            left: c3.left + 10.0,
            top: c3.top + 6.0,
            right: c3.left + 90.0,
            bottom: c3.top + 26.0,
        },
        pal.text,
    );
    draw_text(
        ctx,
        &format!("↓ {}  ↑ {}", fmt_rate(stats.net_down_bps), fmt_rate(stats.net_up_bps)),
        ren.fmt_small_right.as_ref(),
        D2D_RECT_F {
            left: c3.left + 76.0,
            top: c3.top + 6.0,
            right: c3.right - 10.0,
            bottom: c3.top + 26.0,
        },
        pal.subtext,
    );
    let net_peak = down_vals
        .iter()
        .chain(up_vals.iter())
        .copied()
        .fold(64.0 * 1024.0, f32::max);
    let net_graph = D2D_RECT_F {
        left: c3.left + 10.0,
        top: c3.top + 30.0,
        right: c3.right - 10.0,
        bottom: c3.bottom - 8.0,
    };
    draw_sparkline(
        &ren.d2d_factory,
        ctx,
        net_graph,
        &up_vals,
        net_peak,
        pal.green,
        D2D1_COLOR_F { a: 0.18, ..pal.green },
        true,
    );
    draw_sparkline(
        &ren.d2d_factory,
        ctx,
        net_graph,
        &down_vals,
        net_peak,
        pal.accent,
        pal.accent_soft,
        false,
    );

    let disk_rect = D2D_RECT_F {
        left: body.left,
        top: c2.bottom + gap,
        right: body.left + left_w,
        bottom: body.bottom,
    };
    draw_card(ctx, disk_rect, 6.0, pal, 1.0, false);
    let disk_pct = if stats.disk_total > 0 {
        (stats.disk_used as f64 / stats.disk_total as f64 * 100.0).clamp(0.0, 100.0) as f32
    } else {
        0.0
    };
    draw_text(
        ctx,
        &format!(
            "Disk C:   {} / {} GB",
            fmt_gib(stats.disk_used),
            fmt_gib(stats.disk_total)
        ),
        ren.fmt_body.as_ref(),
        D2D_RECT_F {
            left: disk_rect.left + 12.0,
            top: disk_rect.top + 6.0,
            right: disk_rect.right - 56.0,
            bottom: disk_rect.top + 28.0,
        },
        pal.text,
    );
    draw_text(
        ctx,
        &format!("{}%", disk_pct.round() as i32),
        ren.fmt_body_right.as_ref(),
        D2D_RECT_F {
            left: disk_rect.right - 56.0,
            top: disk_rect.top + 6.0,
            right: disk_rect.right - 12.0,
            bottom: disk_rect.top + 28.0,
        },
        pal.text,
    );
    let bar_rect = D2D_RECT_F {
        left: disk_rect.left + 12.0,
        top: disk_rect.bottom - 18.0,
        right: disk_rect.right - 12.0,
        bottom: disk_rect.bottom - 10.0,
    };
    fill_round_rect(ctx, bar_rect, 4.0, pal.track);
    fill_round_rect(
        ctx,
        D2D_RECT_F {
            right: bar_rect.left + (bar_rect.right - bar_rect.left) * (disk_pct / 100.0),
            ..bar_rect
        },
        4.0,
        pal.accent,
    );

    let proc_rect = D2D_RECT_F {
        left: right_left,
        top: body.top,
        right: body.right,
        bottom: body.bottom,
    };
    draw_card(ctx, proc_rect, 6.0, pal, 1.0, false);
    draw_text(
        ctx,
        "Top processes",
        ren.fmt_title.as_ref(),
        D2D_RECT_F {
            left: proc_rect.left + 12.0,
            top: proc_rect.top + 8.0,
            right: proc_rect.right - 84.0,
            bottom: proc_rect.top + 30.0,
        },
        pal.text,
    );
    draw_text(
        ctx,
        "CPU · RAM",
        ren.fmt_small_right.as_ref(),
        D2D_RECT_F {
            left: proc_rect.right - 84.0,
            top: proc_rect.top + 8.0,
            right: proc_rect.right - 12.0,
            bottom: proc_rect.top + 30.0,
        },
        pal.subtext,
    );

    render_process_list(ren, ctx, proc_rect, &input.stats.procs, pal);
}

fn render_metric_card(
    ren: &DcompRenderer,
    ctx: &ID2D1DeviceContext,
    rect: D2D_RECT_F,
    title: &str,
    sub: Option<&str>,
    value: &str,
    series: &[f32],
    max_val: f32,
    pal: &Palette,
) {
    draw_card(ctx, rect, 6.0, pal, 1.0, false);
    draw_text(
        ctx,
        title,
        ren.fmt_title.as_ref(),
        D2D_RECT_F {
            left: rect.left + 10.0,
            top: rect.top + 6.0,
            right: rect.left + 58.0,
            bottom: rect.top + 26.0,
        },
        pal.text,
    );
    if let Some(sub_txt) = sub {
        draw_text(
            ctx,
            sub_txt,
            ren.fmt_small.as_ref(),
            D2D_RECT_F {
                left: rect.left + 48.0,
                top: rect.top + 7.0,
                right: rect.right - 44.0,
                bottom: rect.top + 26.0,
            },
            pal.subtext,
        );
    }
    draw_text(
        ctx,
        value,
        ren.fmt_body_right.as_ref(),
        D2D_RECT_F {
            left: rect.right - 52.0,
            top: rect.top + 6.0,
            right: rect.right - 10.0,
            bottom: rect.top + 26.0,
        },
        pal.text,
    );
    let graph = D2D_RECT_F {
        left: rect.left + 10.0,
        top: rect.top + 30.0,
        right: rect.right - 10.0,
        bottom: rect.bottom - 8.0,
    };
    draw_sparkline(
        &ren.d2d_factory,
        ctx,
        graph,
        series,
        max_val,
        pal.accent,
        pal.accent_soft,
        false,
    );
}

fn render_process_list(
    ren: &DcompRenderer,
    ctx: &ID2D1DeviceContext,
    rect: D2D_RECT_F,
    procs: &[ProcEntry],
    pal: &Palette,
) {
    if procs.is_empty() {
        draw_text(
            ctx,
            "Sampling processes…",
            ren.fmt_small_center.as_ref(),
            rect,
            pal.subtext,
        );
        return;
    }

    let peak = procs.iter().map(|p| p.cpu_pct).fold(1.0f32, f32::max);
    let row_top = rect.top + 36.0;
    let row_h = ((rect.bottom - 10.0 - row_top) / 6.0).min(36.0);

    for (i, p) in procs.iter().take(6).enumerate() {
        let rr = D2D_RECT_F {
            left: rect.left + 10.0,
            top: row_top + i as f32 * row_h + 2.0,
            right: rect.right - 10.0,
            bottom: row_top + (i + 1) as f32 * row_h - 2.0,
        };
        fill_round_rect(ctx, rr, 6.0, pal.card);
        let fill_frac = (p.cpu_pct / peak).clamp(0.0, 1.0);
        if fill_frac > 0.01 {
            fill_round_rect(
                ctx,
                D2D_RECT_F {
                    right: rr.left + (rr.right - rr.left) * fill_frac,
                    ..rr
                },
                6.0,
                pal.accent_soft,
            );
        }
        let label = if p.count > 1 {
            format!("{} ×{}", p.name, p.count)
        } else {
            p.name.clone()
        };
        draw_text(
            ctx,
            &label,
            ren.fmt_small.as_ref(),
            D2D_RECT_F {
                left: rr.left + 8.0,
                top: rr.top,
                right: rr.right - 108.0,
                bottom: rr.bottom,
            },
            pal.text,
        );
        draw_text(
            ctx,
            &format!("{:.1}%", p.cpu_pct),
            ren.fmt_small_right.as_ref(),
            D2D_RECT_F {
                left: rr.right - 106.0,
                top: rr.top,
                right: rr.right - 60.0,
                bottom: rr.bottom,
            },
            pal.text,
        );
        draw_text(
            ctx,
            &fmt_mem(p.mem_bytes),
            ren.fmt_small_right.as_ref(),
            D2D_RECT_F {
                left: rr.right - 60.0,
                top: rr.top,
                right: rr.right - 8.0,
                bottom: rr.bottom,
            },
            pal.subtext,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_math_works() {
        assert!(is_leap_year(2024));
        assert!(!is_leap_year(2025));
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 11), 30);
        assert_eq!(shift_month(2026, 11, 2), (2027, 1));
        assert_eq!(shift_month(2026, 1, -1), (2025, 12));
        assert_eq!(first_weekday(2026, 11), 0);
    }
}
