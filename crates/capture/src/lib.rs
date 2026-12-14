#[cfg(windows)]
mod win_cursor;
#[cfg(windows)]
mod win_desktop;
#[cfg(windows)]
mod win_h264;

use crosslink_input::{get_cursor_position, get_screen_info};
use crosslink_protocol::{MonitorRect, StreamQuality};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::{ColorType, ImageEncoder};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};
use thiserror::Error;
use tracing::{debug, warn};

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("screen capture failed: {0}")]
    Failed(String),
    #[error("virtual display unavailable: {0}")]
    VirtualDisplayUnavailable(String),
}

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub monitor_index: u32,
    pub width: u32,
    pub height: u32,
    pub jpeg_bytes: Vec<u8>,
}

/// Configuration for a persistent headless desktop capture session.
#[derive(Debug, Clone, Copy)]
pub struct DesktopCaptureConfig {
    /// Viewer's physical pixel budget (up to 3840x2160). Native resolution is kept 1:1 when it fits.
    pub max_width: u32,
    pub max_height: u32,
    /// When true, prefer hardware/software H.264 video streaming + sharp still refresh.
    /// When false (legacy v1 peer or no WebCodecs), emit sharp 4:4:4 JPEG frames.
    pub prefer_h264: bool,
    /// When true (Desktop v3), emit lossless PNG still frames and dirty-rect lossless patches
    /// so text and UI stay pixel-identical to a native monitor during typing/hovering.
    pub allow_lossless_patches: bool,
    pub target_fps: u8,
}

impl Default for DesktopCaptureConfig {
    fn default() -> Self {
        Self {
            max_width: 3840,
            max_height: 2160,
            prefer_h264: false,
            allow_lossless_patches: false,
            target_fps: 60,
        }
    }
}

/// Encoded desktop frame emitted by `DesktopCapturer`.
#[derive(Debug, Clone)]
pub enum DesktopFramePayload {
    H264 {
        width: u32,
        height: u32,
        timestamp_us: u64,
        is_keyframe: bool,
        data: Vec<u8>,
    },
    Jpeg {
        width: u32,
        height: u32,
        data: Vec<u8>,
        /// True when this is a sharp 4:4:4 still-frame refresh emitted after H.264 motion settles.
        is_still_refresh: bool,
    },
    /// Lossless PNG or 4:4:4 near-lossless image patch (full-screen or dirty-rect region).
    Patch {
        frame_w: u32,
        frame_h: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        is_png: bool,
        data: Vec<u8>,
    },
}

/// Outcome of a persistent headless desktop capture step.
#[derive(Debug, Clone)]
pub enum DesktopCaptureOutcome {
    Frame(DesktopFramePayload),
    /// Desktop pixels have not changed since the last encoded frame.
    Unchanged,
}

#[cfg(windows)]
pub use win_cursor::CursorShapeSampler;
#[cfg(windows)]
pub use win_desktop::DesktopCapturer;

#[cfg(not(windows))]
#[derive(Default)]
pub struct CursorShapeSampler;

#[cfg(not(windows))]
impl CursorShapeSampler {
    pub fn new() -> Self {
        Self
    }

    pub fn sample_if_changed(&mut self) -> Option<crosslink_protocol::DesktopCursorShape> {
        None
    }
}

#[cfg(not(windows))]
pub struct DesktopCapturer;

#[cfg(not(windows))]
impl DesktopCapturer {
    pub fn new(
        _output: crosslink_input::DesktopOutput,
        _config: DesktopCaptureConfig,
    ) -> Result<Self, CaptureError> {
        Err(CaptureError::Failed("仅支持 Windows 被控机".into()))
    }

    pub fn is_dxgi_active(&self) -> bool {
        false
    }

    pub fn is_h264_active(&self) -> bool {
        false
    }

    pub fn request_keyframe(&mut self) {}

    pub fn set_bitrate(&mut self, _bps: u32) {}

    pub fn capture_next(
        &mut self,
        _wait_ms: u32,
        _jpeg_quality: u8,
    ) -> Result<DesktopCaptureOutcome, CaptureError> {
        Err(CaptureError::Failed("仅支持 Windows 被控机".into()))
    }
}

/// Full-resolution lossless frozen monitor screenshot used by CrossLink's free-region Snip tool.
#[derive(Debug, Clone)]
pub struct SnipCaptureResult {
    pub monitor_index: u32,
    /// Native OS monitor coordinates (physical px on Windows/Linux, logical points on macOS).
    pub monitor_x: i32,
    pub monitor_y: i32,
    pub monitor_width: i32,
    pub monitor_height: i32,
    /// Actual captured PNG dimensions in native pixels (e.g. 2x Retina on macOS).
    pub pixel_width: u32,
    pub pixel_height: u32,
    /// Fast lossless PNG payload.
    pub png_bytes: Vec<u8>,
}

fn quality_params(quality: StreamQuality) -> Option<(u32, u8, u64)> {
    // Maximum width, JPEG quality, frame interval in milliseconds.
    match quality {
        StreamQuality::Reserved => None,
        StreamQuality::PipLive => Some((960, 70, 90)),
        StreamQuality::SidecarHd => Some((1600, 76, 45)),
    }
}

fn select_monitor(monitor_index: u32) -> MonitorRect {
    let info = get_screen_info();
    if let Some(m) = info.monitors.get(monitor_index as usize) {
        return m.clone();
    }
    info.monitors
        .into_iter()
        .find(|m| m.is_primary)
        .unwrap_or(MonitorRect {
            x: info.virtual_x,
            y: info.virtual_y,
            width: info.virtual_width.max(1),
            height: info.virtual_height.max(1),
            scale_factor: 1.0,
            is_primary: true,
        })
}

/// Reusable per-streamer pixel buffers so continuous capture does ZERO multi-MB heap
/// allocations per frame (prevents GC/allocator churn at 10-60 FPS across 4K/Retina displays).
#[derive(Default)]
struct CaptureScratch {
    #[cfg(windows)]
    bgra: Vec<u8>,
    #[cfg(windows)]
    scaled_bgra: Vec<u8>,
    #[cfg(windows)]
    wic: Option<win_desktop::WicJpegEncoder>,
    #[cfg(windows)]
    wic_attempted: bool,
    rgb: Vec<u8>,
}

fn encode_rgb_jpeg(rgb: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, CaptureError> {
    let mut out = Vec::with_capacity((width * height / 6).max(4096) as usize);
    let mut enc = JpegEncoder::new_with_quality(&mut out, quality);
    enc.encode(rgb, width, height, ColorType::Rgb8.into())
        .map_err(|e| CaptureError::Failed(format!("JPEG encode failed: {e}")))?;
    Ok(out)
}

/// Fast lossless RGB PNG encoder from strided 32-bit BGRA pixels (vectorized BGRA->RGB + NoFilter fast deflate).
#[allow(dead_code)]
fn encode_bgra_strided_fast_png(
    bgra: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
) -> Result<Vec<u8>, CaptureError> {
    if width == 0 || height == 0 {
        return Err(CaptureError::Failed("Empty capture dimensions".into()));
    }
    let stride = bytes_per_row.max(width * 4);
    let row_bytes_src = width * 4;
    let row_bytes_dst = width * 3;
    let mut rgb = vec![0u8; height * row_bytes_dst];
    for y in 0..height {
        let src_start = y * stride;
        let Some(src_row) = bgra.get(src_start..src_start + row_bytes_src) else {
            break;
        };
        let dst_row = &mut rgb[y * row_bytes_dst..(y + 1) * row_bytes_dst];
        for (px, dst) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(3)) {
            dst[0] = px[2];
            dst[1] = px[1];
            dst[2] = px[0];
        }
    }
    let mut out = Vec::with_capacity((width * height / 3).max(16384));
    let enc = PngEncoder::new_with_quality(&mut out, CompressionType::Fast, PngFilterType::NoFilter);
    enc.write_image(&rgb, width as u32, height as u32, ColorType::Rgb8.into())
        .map_err(|e| CaptureError::Failed(format!("PNG encode failed: {e}")))?;
    Ok(out)
}

fn select_monitor_at_cursor() -> (u32, MonitorRect) {
    let (cx, cy) = get_cursor_position();
    let info = get_screen_info();
    for (idx, m) in info.monitors.iter().enumerate() {
        if cx >= m.x && cx < m.x + m.width && cy >= m.y && cy < m.y + m.height {
            return (idx as u32, m.clone());
        }
    }
    for (idx, m) in info.monitors.iter().enumerate() {
        if m.is_primary {
            return (idx as u32, m.clone());
        }
    }
    if let Some(first) = info.monitors.into_iter().next() {
        return (0, first);
    }
    (
        0,
        MonitorRect {
            x: info.virtual_x,
            y: info.virtual_y,
            width: info.virtual_width.max(1),
            height: info.virtual_height.max(1),
            scale_factor: 1.0,
            is_primary: true,
        },
    )
}

/// Capture a full-resolution lossless PNG freeze-frame of whichever monitor currently contains
/// the mouse cursor (multi-monitor & HiDPI/Retina safe).
pub fn capture_monitor_at_cursor_png() -> Result<SnipCaptureResult, CaptureError> {
    let (monitor_index, mon) = select_monitor_at_cursor();

    #[cfg(windows)]
    {
        win_capture::capture_rect_png(&mon, monitor_index)
    }
    #[cfg(target_os = "macos")]
    {
        mac_capture::capture_rect_png(&mon, monitor_index)
    }
    #[cfg(target_os = "linux")]
    {
        linux_capture::capture_rect_png(&mon, monitor_index)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (monitor_index, mon);
        Err(CaptureError::Failed("Unsupported OS".into()))
    }
}

/// Fast single-pass strided BGRA -> scaled RGB downsampler writing into a reusable buffer
/// (zero intermediate full-res RGB allocation; works for Win32 GDI, macOS CGImage, and X11).
fn downscale_bgra_strided_to_rgb(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    bytes_per_row: usize,
    max_w: u32,
    dst_rgb: &mut Vec<u8>,
) -> (u32, u32) {
    let (dst_w, dst_h) = if src_w as u32 > max_w {
        let scale = max_w as f64 / src_w as f64;
        (max_w as usize, ((src_h as f64 * scale).round() as usize).max(1))
    } else {
        (src_w.max(1), src_h.max(1))
    };

    let needed = dst_w * dst_h * 3;
    dst_rgb.resize(needed, 0);
    let stride = bytes_per_row.max(src_w * 4);
    if dst_w == src_w && dst_h == src_h {
        let src_row_bytes = src_w * 4;
        let dst_row_bytes = dst_w * 3;
        for dy in 0..dst_h {
            let src_start = dy * stride;
            let Some(src_row) = bgra.get(src_start..src_start + src_row_bytes) else {
                break;
            };
            let dst_row = &mut dst_rgb[dy * dst_row_bytes..(dy + 1) * dst_row_bytes];
            for (px, dst) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(3)) {
                dst[0] = px[2];
                dst[1] = px[1];
                dst[2] = px[0];
            }
        }
        return (dst_w as u32, dst_h as u32);
    }

    let x_step = (((src_w as u64) << 16) / (dst_w as u64)).max(1);
    let y_step = (((src_h as u64) << 16) / (dst_h as u64)).max(1);
    let mut sy_fp: u64 = 0;
    for dy in 0..dst_h {
        let sy = ((sy_fp >> 16) as usize).min(src_h.saturating_sub(1));
        sy_fp += y_step;
        let src_start = sy * stride;
        let Some(src_row) = bgra.get(src_start..src_start + src_w * 4) else {
            break;
        };
        let dst_row = &mut dst_rgb[dy * dst_w * 3..(dy + 1) * dst_w * 3];
        let mut sx_fp: u64 = 0;
        for dst in dst_row.chunks_exact_mut(3) {
            let sx = ((sx_fp >> 16) as usize).min(src_w.saturating_sub(1));
            sx_fp += x_step;
            let sp = sx * 4;
            dst[0] = src_row[sp + 2];
            dst[1] = src_row[sp + 1];
            dst[2] = src_row[sp];
        }
    }
    (dst_w as u32, dst_h as u32)
}

fn capture_monitor_jpeg_with_scratch(
    monitor_index: u32,
    quality: StreamQuality,
    mon: &MonitorRect,
    scratch: &mut CaptureScratch,
) -> Result<CapturedFrame, CaptureError> {
    let (max_w, jpeg_q, _) = quality_params(quality)
        .ok_or_else(|| CaptureError::Failed("Retired stream quality".into()))?;

    #[cfg(windows)]
    {
        win_capture::capture_rect_jpeg(mon, monitor_index, max_w, jpeg_q, scratch)
    }
    #[cfg(target_os = "macos")]
    {
        mac_capture::capture_rect_jpeg(mon, monitor_index, max_w, jpeg_q, scratch)
    }
    #[cfg(target_os = "linux")]
    {
        linux_capture::capture_rect_jpeg(mon, monitor_index, max_w, jpeg_q, scratch)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (mon, max_w, jpeg_q, scratch);
        Err(CaptureError::Failed("Unsupported OS".into()))
    }
}

/// Capture the exact output approved locally. Recheck after capture so a
/// display hotplug cannot silently redirect a stream to a different monitor.
pub fn capture_desktop(output: &crosslink_input::DesktopOutput) -> Result<CapturedFrame, CaptureError> {
    let mon = &output.monitor;
    if !(2..=8192).contains(&mon.width) || !(2..=8192).contains(&mon.height)
        || mon.width * mon.height > 16_777_216
        || !crosslink_input::desktop_outputs().iter().any(|o| o == output)
    {
        return Err(CaptureError::Failed("显示输出已改变或分辨率不支持".into()));
    }
    #[cfg(windows)]
    {
        let mut scratch = CaptureScratch::default();
        let frame = win_capture::capture_rect_jpeg(mon, 0, 1920, 82, &mut scratch)?;
        if !crosslink_input::desktop_outputs().iter().any(|o| o == output) {
            return Err(CaptureError::Failed("显示输出已改变".into()));
        }
        Ok(frame)
    }
    #[cfg(not(windows))]
    Err(CaptureError::Failed("仅支持 Windows 被控机".into()))
}

/// Capture a single JPEG frame of `monitor_index` scaled to `quality`.
pub fn capture_monitor_jpeg(
    monitor_index: u32,
    quality: StreamQuality,
) -> Result<CapturedFrame, CaptureError> {
    let mon = select_monitor(monitor_index);
    let mut scratch = CaptureScratch::default();
    capture_monitor_jpeg_with_scratch(monitor_index, quality, &mon, &mut scratch)
}

/// Background adaptive-rate display streamer for PiP and Sidecar HD.
pub struct ScreenStreamer {
    stop: Arc<AtomicBool>,
}

impl ScreenStreamer {
    pub fn start<F>(monitor_index: u32, quality: StreamQuality, on_frame: F) -> Self
    where
        F: Fn(CapturedFrame) + Send + 'static,
    {
        Self::start_gated(monitor_index, quality, || true, on_frame)
    }

    /// Backpressure-aware streamer: calls `can_send()` before capturing each frame so slow Wi-Fi
    /// never builds up a multi-second queue of stale JPEG frames.
    pub fn start_gated<G, F>(
        monitor_index: u32,
        quality: StreamQuality,
        can_send: G,
        on_frame: F,
    ) -> Self
    where
        G: Fn() -> bool + Send + 'static,
        F: Fn(CapturedFrame) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let th_stop = Arc::clone(&stop);
        let Some((_, _, interval_ms)) = quality_params(quality) else {
            return Self { stop };
        };
        let interval = Duration::from_millis(interval_ms);

        let _ = thread::Builder::new()
            .name("crosslink-screen-stream".into())
            .spawn(move || {
                debug!(
                    "ScreenStreamer started (monitor={}, quality={:?}, interval={}ms)",
                    monitor_index, quality, interval_ms
                );
                let mut scratch = CaptureScratch::default();
                let mut cached_mon = select_monitor(monitor_index);
                let mut last_mon_refresh = Instant::now();
                let mut consecutive_errs: u32 = 0;

                while !th_stop.load(Ordering::Acquire) {
                    if !can_send() {
                        tracing::trace!(target: "crosslink_count", frame_skipped = 1u64);
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    // Refresh monitor geometry at most once every 5s instead of every frame.
                    if last_mon_refresh.elapsed() >= Duration::from_secs(5) {
                        cached_mon = select_monitor(monitor_index);
                        last_mon_refresh = Instant::now();
                    }
                    let t0 = Instant::now();
                    match capture_monitor_jpeg_with_scratch(
                        monitor_index,
                        quality,
                        &cached_mon,
                        &mut scratch,
                    ) {
                        Ok(frame) => {
                            consecutive_errs = 0;
                            tracing::trace!(target: "crosslink_count", frames_encoded = 1u64,
                                encode_us = t0.elapsed().as_micros() as u64);
                            on_frame(frame);
                        }
                        Err(e) => {
                            tracing::trace!(target: "crosslink_count", capture_errors = 1u64);
                            consecutive_errs = consecutive_errs.saturating_add(1);
                            if consecutive_errs == 1 || consecutive_errs % 10 == 0 {
                                tracing::warn!(target: "crosslink_audit", event = "capture.failed", error = %e);
                                warn!("Screen capture frame error (#{consecutive_errs}): {e}");
                            }
                            let backoff_ms = if consecutive_errs >= 3 { 1500 } else { 500 };
                            let mut rem = Duration::from_millis(backoff_ms);
                            while rem > Duration::ZERO && !th_stop.load(Ordering::Acquire) {
                                let step = rem.min(Duration::from_millis(50));
                                thread::sleep(step);
                                rem = rem.saturating_sub(step);
                            }
                            continue;
                        }
                    }
                    let elapsed = t0.elapsed();
                    if elapsed < interval {
                        let mut rem = interval - elapsed;
                        while rem > Duration::ZERO && !th_stop.load(Ordering::Acquire) {
                            let step = rem.min(Duration::from_millis(30));
                            thread::sleep(step);
                            rem = rem.saturating_sub(step);
                        }
                    }
                }
                debug!("ScreenStreamer stopped");
            });

        Self { stop }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for ScreenStreamer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Cross-platform handle to a dynamically created virtual extended monitor (native on macOS 12+).
pub struct VirtualDisplayHandle {
    #[cfg(target_os = "macos")]
    _inner: mac_virtual_display::MacVirtualDisplay,
    pub display_index: u32,
    pub width: u32,
    pub height: u32,
    pub is_virtual: bool,
}

/// Returns whether this OS can create a userspace virtual extended monitor without extra kernel drivers.
pub fn is_virtual_display_supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        static CACHED: OnceLock<bool> = OnceLock::new();
        *CACHED.get_or_init(mac_virtual_display::is_available)
    }
    #[cfg(not(target_os = "macos"))]
    {
        // On Windows/Linux, Sidecar can immediately stream any secondary physical or installed virtual display.
        get_screen_info().monitors.len() > 1
    }
}

/// Attempt to create a virtual extended display (macOS native `CGVirtualDisplay`), or pick a
/// secondary physical/virtual display if present, falling back cleanly to primary mirror/extend.
pub fn open_sidecar_display(width: u32, height: u32, fps: u32) -> Result<VirtualDisplayHandle, CaptureError> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(vd) = mac_virtual_display::MacVirtualDisplay::create(width, height, fps) {
            // Give CoreGraphics ~250ms to register the new virtual display in CGGetActiveDisplayList.
            thread::sleep(Duration::from_millis(250));
            let monitors = get_screen_info().monitors;
            let idx = (monitors.len().saturating_sub(1)) as u32;
            return Ok(VirtualDisplayHandle {
                _inner: vd,
                display_index: idx,
                width,
                height,
                is_virtual: true,
            });
        }
        Err(CaptureError::VirtualDisplayUnavailable(
            "CGVirtualDisplay 创建失败，将直接串流现有屏幕".into(),
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (width, height, fps);
        let monitors = get_screen_info().monitors;
        let idx = if monitors.len() > 1 {
            (monitors.len() - 1) as u32
        } else {
            0
        };
        let m = select_monitor(idx);
        Ok(VirtualDisplayHandle {
            display_index: idx,
            width: m.width as u32,
            height: m.height as u32,
            is_virtual: monitors.len() > 1,
        })
    }
}

// =========================================================================
// Windows Native GDI BitBlt Capture (zero external deps, multi-monitor safe)
// =========================================================================

#[cfg(windows)]
mod win_capture {
    use super::{
        downscale_bgra_strided_to_rgb, encode_bgra_strided_fast_png, encode_rgb_jpeg, CaptureError,
        CaptureScratch, CapturedFrame, SnipCaptureResult,
    };
    use crosslink_protocol::MonitorRect;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::null_mut;
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        SRCCOPY,
    };

    pub fn capture_rect_jpeg(
        mon: &MonitorRect,
        monitor_index: u32,
        max_w: u32,
        jpeg_quality: u8,
        scratch: &mut CaptureScratch,
    ) -> Result<CapturedFrame, CaptureError> {
        let w = mon.width.max(1);
        let h = mon.height.max(1);

        unsafe {
            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return Err(CaptureError::Failed("GetDC(NULL) returned null".into()));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(null_mut(), screen_dc);
                return Err(CaptureError::Failed("CreateCompatibleDC failed".into()));
            }
            let bmp = CreateCompatibleBitmap(screen_dc, w, h);
            if bmp.is_null() {
                DeleteDC(mem_dc);
                ReleaseDC(null_mut(), screen_dc);
                return Err(CaptureError::Failed("CreateCompatibleBitmap failed".into()));
            }

            let old = SelectObject(mem_dc, bmp);
            let ok = BitBlt(mem_dc, 0, 0, w, h, screen_dc, mon.x, mon.y, SRCCOPY);
            if ok == 0 {
                SelectObject(mem_dc, old);
                DeleteObject(bmp);
                DeleteDC(mem_dc);
                ReleaseDC(null_mut(), screen_dc);
                return Err(CaptureError::Failed("BitBlt failed".into()));
            }

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h; // Top-down DIB
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let needed_bgra = (w as usize) * (h as usize) * 4;
            scratch.bgra.resize(needed_bgra, 0);
            let lines = GetDIBits(
                mem_dc,
                bmp,
                0,
                h as u32,
                scratch.bgra.as_mut_ptr() as *mut c_void,
                &mut bmi,
                DIB_RGB_COLORS,
            );

            SelectObject(mem_dc, old);
            DeleteObject(bmp);
            DeleteDC(mem_dc);
            ReleaseDC(null_mut(), screen_dc);

            if lines == 0 {
                return Err(CaptureError::Failed("GetDIBits returned 0".into()));
            }

            if !scratch.wic_attempted {
                scratch.wic_attempted = true;
                scratch.wic = super::win_desktop::WicJpegEncoder::new().ok();
            }
            if let Some(wic) = scratch.wic.as_mut() {
                let encoded = if (w as u32) > max_w {
                    let (dw, dh) = super::win_desktop::downscale_bgra_strided_to_bgra(
                        &scratch.bgra,
                        w as usize,
                        h as usize,
                        (w as usize) * 4,
                        max_w,
                        &mut scratch.scaled_bgra,
                    );
                    wic.encode_bgra(&scratch.scaled_bgra, dw, dh, dw * 4, jpeg_quality, false)
                        .map(|jpeg_bytes| (dw, dh, jpeg_bytes))
                } else {
                    wic.encode_bgra(
                        &scratch.bgra,
                        w as u32,
                        h as u32,
                        (w as u32) * 4,
                        jpeg_quality,
                        false,
                    )
                    .map(|jpeg_bytes| (w as u32, h as u32, jpeg_bytes))
                };
                if let Ok((dst_w, dst_h, jpeg_bytes)) = encoded {
                    return Ok(CapturedFrame {
                        monitor_index,
                        width: dst_w,
                        height: dst_h,
                        jpeg_bytes,
                    });
                }
                scratch.wic = None;
            }

            let (dst_w, dst_h) = downscale_bgra_strided_to_rgb(
                &scratch.bgra,
                w as usize,
                h as usize,
                (w as usize) * 4,
                max_w,
                &mut scratch.rgb,
            );
            let jpeg_bytes = encode_rgb_jpeg(&scratch.rgb, dst_w, dst_h, jpeg_quality)?;
            Ok(CapturedFrame {
                monitor_index,
                width: dst_w,
                height: dst_h,
                jpeg_bytes,
            })
        }
    }

    pub fn capture_rect_png(
        mon: &MonitorRect,
        monitor_index: u32,
    ) -> Result<SnipCaptureResult, CaptureError> {
        let w = mon.width.max(1);
        let h = mon.height.max(1);

        unsafe {
            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return Err(CaptureError::Failed("GetDC(NULL) returned null".into()));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(null_mut(), screen_dc);
                return Err(CaptureError::Failed("CreateCompatibleDC failed".into()));
            }
            let bmp = CreateCompatibleBitmap(screen_dc, w, h);
            if bmp.is_null() {
                DeleteDC(mem_dc);
                ReleaseDC(null_mut(), screen_dc);
                return Err(CaptureError::Failed("CreateCompatibleBitmap failed".into()));
            }

            let old = SelectObject(mem_dc, bmp);
            let ok = BitBlt(mem_dc, 0, 0, w, h, screen_dc, mon.x, mon.y, SRCCOPY);
            if ok == 0 {
                SelectObject(mem_dc, old);
                DeleteObject(bmp);
                DeleteDC(mem_dc);
                ReleaseDC(null_mut(), screen_dc);
                return Err(CaptureError::Failed("BitBlt failed".into()));
            }

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
            let lines = GetDIBits(
                mem_dc,
                bmp,
                0,
                h as u32,
                bgra.as_mut_ptr() as *mut c_void,
                &mut bmi,
                DIB_RGB_COLORS,
            );

            SelectObject(mem_dc, old);
            DeleteObject(bmp);
            DeleteDC(mem_dc);
            ReleaseDC(null_mut(), screen_dc);

            if lines == 0 {
                return Err(CaptureError::Failed("GetDIBits returned 0".into()));
            }

            let png_bytes =
                encode_bgra_strided_fast_png(&bgra, w as usize, h as usize, (w as usize) * 4)?;
            Ok(SnipCaptureResult {
                monitor_index,
                monitor_x: mon.x,
                monitor_y: mon.y,
                monitor_width: w,
                monitor_height: h,
                pixel_width: w as u32,
                pixel_height: h as u32,
                png_bytes,
            })
        }
    }
}

// =========================================================================
// macOS Screen Capture (Fast In-Memory CGDisplayCreateImage + Safe Fallback)
// =========================================================================

#[cfg(target_os = "macos")]
mod mac_capture {
    use super::{
        downscale_bgra_strided_to_rgb, encode_bgra_strided_fast_png, encode_rgb_jpeg, CaptureError,
        CaptureScratch, CapturedFrame, SnipCaptureResult,
    };
    use crosslink_protocol::MonitorRect;
    use image::imageops::FilterType;
    use libc::c_void;
    use std::path::PathBuf;
    use std::process::Command;

    type CGImageRef = *mut c_void;
    type CGDataProviderRef = *mut c_void;
    type CFDataRef = *const c_void;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGGetActiveDisplayList(
            max_displays: u32,
            active_displays: *mut u32,
            display_count: *mut u32,
        ) -> i32;
        fn CGDisplayCreateImage(display: u32) -> CGImageRef;
        fn CGImageRelease(image: CGImageRef);
        fn CGImageGetWidth(image: CGImageRef) -> usize;
        fn CGImageGetHeight(image: CGImageRef) -> usize;
        fn CGImageGetBytesPerRow(image: CGImageRef) -> usize;
        fn CGImageGetBitsPerPixel(image: CGImageRef) -> usize;
        fn CGImageGetDataProvider(image: CGImageRef) -> CGDataProviderRef;
        fn CGDataProviderCopyData(provider: CGDataProviderRef) -> CFDataRef;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFDataGetBytePtr(data: CFDataRef) -> *const u8;
        fn CFDataGetLength(data: CFDataRef) -> isize;
        fn CFRelease(cf: *const c_void);
    }

    struct TempFileGuard(PathBuf);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn capture_in_memory_cg(
        monitor_index: u32,
        max_w: u32,
        jpeg_quality: u8,
        scratch: &mut CaptureScratch,
    ) -> Option<CapturedFrame> {
        unsafe {
            let mut displays = [0u32; 16];
            let mut count = 0u32;
            let disp_id = if CGGetActiveDisplayList(16, displays.as_mut_ptr(), &mut count) == 0
                && count > 0
            {
                displays
                    .get(monitor_index as usize)
                    .copied()
                    .unwrap_or(displays[0])
            } else {
                CGMainDisplayID()
            };

            let img = CGDisplayCreateImage(disp_id);
            if img.is_null() {
                return None;
            }
            let w = CGImageGetWidth(img);
            let h = CGImageGetHeight(img);
            let bpr = CGImageGetBytesPerRow(img);
            let bpp = CGImageGetBitsPerPixel(img);
            if w == 0 || h == 0 || bpp != 32 {
                CGImageRelease(img);
                return None;
            }

            let provider = CGImageGetDataProvider(img);
            if provider.is_null() {
                CGImageRelease(img);
                return None;
            }
            let cf_data = CGDataProviderCopyData(provider);
            if cf_data.is_null() {
                CGImageRelease(img);
                return None;
            }

            let len = CFDataGetLength(cf_data).max(0) as usize;
            let ptr = CFDataGetBytePtr(cf_data);
            let result = if !ptr.is_null() && len >= bpr * h {
                let bgra = std::slice::from_raw_parts(ptr, len);
                let (dst_w, dst_h) = downscale_bgra_strided_to_rgb(
                    bgra,
                    w,
                    h,
                    bpr,
                    max_w,
                    &mut scratch.rgb,
                );
                encode_rgb_jpeg(&scratch.rgb, dst_w, dst_h, jpeg_quality)
                    .ok()
                    .map(|jpeg_bytes| CapturedFrame {
                        monitor_index,
                        width: dst_w,
                        height: dst_h,
                        jpeg_bytes,
                    })
            } else {
                None
            };

            CFRelease(cf_data);
            CGImageRelease(img);
            result
        }
    }

    pub fn capture_rect_jpeg(
        mon: &MonitorRect,
        monitor_index: u32,
        max_w: u32,
        jpeg_quality: u8,
        scratch: &mut CaptureScratch,
    ) -> Result<CapturedFrame, CaptureError> {
        // Fast zero-disk, zero-subprocess CoreGraphics in-memory path (~10x faster!).
        if let Some(frame) = capture_in_memory_cg(monitor_index, max_w, jpeg_quality, scratch) {
            return Ok(frame);
        }

        // Safe fallback (e.g. macOS 15+ where CGDisplayCreateImage may require ScreenCaptureKit)
        // with deterministic RAII temp-file cleanup so `/tmp` never accumulates stray files.
        let tmp = TempFileGuard(
            std::env::temp_dir().join(format!("crosslink-cap-{}.jpg", uuid::Uuid::new_v4())),
        );
        let rect_arg = format!("{},{},{},{}", mon.x, mon.y, mon.width.max(1), mon.height.max(1));
        let status = Command::new("/usr/sbin/screencapture")
            .args(["-x", "-t", "jpg", "-R", &rect_arg])
            .arg(&tmp.0)
            .status()
            .map_err(|e| CaptureError::Failed(format!("screencapture launch failed: {e}")))?;
        if !status.success() {
            return Err(CaptureError::Failed(
                "screencapture 失败（请在 macOS「隐私与安全性 -> 录屏」允许 CrossLink）".into(),
            ));
        }

        let raw = std::fs::read(&tmp.0)
            .map_err(|e| CaptureError::Failed(format!("read capture file failed: {e}")))?;

        let img = image::load_from_memory(&raw)
            .map_err(|e| CaptureError::Failed(format!("decode capture jpeg failed: {e}")))?;
        let resized = if img.width() > max_w {
            let new_h = ((img.height() as f64) * (max_w as f64 / img.width() as f64))
                .round()
                .max(1.0) as u32;
            img.resize_exact(max_w, new_h, FilterType::Triangle)
        } else {
            img
        };
        let rgb = resized.to_rgb8();
        let (w, h) = rgb.dimensions();
        let jpeg_bytes = encode_rgb_jpeg(rgb.as_raw(), w, h, jpeg_quality)?;
        Ok(CapturedFrame {
            monitor_index,
            width: w,
            height: h,
            jpeg_bytes,
        })
    }

    fn parse_png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
        if png.len() >= 24 && &png[0..8] == b"\x89PNG\r\n\x1a\n" {
            let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
            let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        }
        None
    }

    fn capture_in_memory_cg_png(
        mon: &MonitorRect,
        monitor_index: u32,
    ) -> Option<SnipCaptureResult> {
        unsafe {
            let mut displays = [0u32; 16];
            let mut count = 0u32;
            let disp_id = if CGGetActiveDisplayList(16, displays.as_mut_ptr(), &mut count) == 0
                && count > 0
            {
                displays
                    .get(monitor_index as usize)
                    .copied()
                    .unwrap_or(displays[0])
            } else {
                CGMainDisplayID()
            };

            let img = CGDisplayCreateImage(disp_id);
            if img.is_null() {
                return None;
            }
            let w = CGImageGetWidth(img);
            let h = CGImageGetHeight(img);
            let bpr = CGImageGetBytesPerRow(img);
            let bpp = CGImageGetBitsPerPixel(img);
            if w == 0 || h == 0 || bpp != 32 {
                CGImageRelease(img);
                return None;
            }
            let provider = CGImageGetDataProvider(img);
            if provider.is_null() {
                CGImageRelease(img);
                return None;
            }
            let cf_data = CGDataProviderCopyData(provider);
            if cf_data.is_null() {
                CGImageRelease(img);
                return None;
            }
            let len = CFDataGetLength(cf_data).max(0) as usize;
            let ptr = CFDataGetBytePtr(cf_data);
            let res = if !ptr.is_null() && len >= bpr * h {
                let bgra = std::slice::from_raw_parts(ptr, len);
                encode_bgra_strided_fast_png(bgra, w, h, bpr)
                    .ok()
                    .map(|png_bytes| SnipCaptureResult {
                        monitor_index,
                        monitor_x: mon.x,
                        monitor_y: mon.y,
                        monitor_width: mon.width.max(1),
                        monitor_height: mon.height.max(1),
                        pixel_width: w as u32,
                        pixel_height: h as u32,
                        png_bytes,
                    })
            } else {
                None
            };
            CFRelease(cf_data);
            CGImageRelease(img);
            res
        }
    }

    pub fn capture_rect_png(
        mon: &MonitorRect,
        monitor_index: u32,
    ) -> Result<SnipCaptureResult, CaptureError> {
        if let Some(res) = capture_in_memory_cg_png(mon, monitor_index) {
            return Ok(res);
        }

        // macOS 15+ safe fallback via `/usr/sbin/screencapture -x -t png` (zero re-encode!).
        let tmp = TempFileGuard(
            std::env::temp_dir().join(format!("crosslink-snip-{}.png", uuid::Uuid::new_v4())),
        );
        let rect_arg = format!(
            "{},{},{},{}",
            mon.x,
            mon.y,
            mon.width.max(1),
            mon.height.max(1)
        );
        let status = Command::new("/usr/sbin/screencapture")
            .args(["-x", "-t", "png", "-R", &rect_arg])
            .arg(&tmp.0)
            .status()
            .map_err(|e| CaptureError::Failed(format!("screencapture launch failed: {e}")))?;
        if !status.success() {
            return Err(CaptureError::Failed(
                "截图失败：请在 macOS「系统设置 -> 隐私与安全性 -> 录屏与系统录音」允许 CrossLink KVM".into(),
            ));
        }
        let png_bytes = std::fs::read(&tmp.0)
            .map_err(|e| CaptureError::Failed(format!("read capture png failed: {e}")))?;
        let (pw, ph) = parse_png_dimensions(&png_bytes)
            .unwrap_or((mon.width.max(1) as u32, mon.height.max(1) as u32));
        Ok(SnipCaptureResult {
            monitor_index,
            monitor_x: mon.x,
            monitor_y: mon.y,
            monitor_width: mon.width.max(1),
            monitor_height: mon.height.max(1),
            pixel_width: pw,
            pixel_height: ph,
            png_bytes,
        })
    }
}

#[cfg(target_os = "macos")]
mod mac_virtual_display {
    use super::CaptureError;
    use libc::{c_char, c_void};
    use std::ffi::CString;
    use std::ptr::{null, null_mut};

    type Id = *mut c_void;
    type Sel = *mut c_void;
    type Cls = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {}

    #[link(name = "objc", kind = "dylib")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Cls;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const c_char,
            encoding: u32,
        ) -> Id;
        fn CFRelease(cf: *const c_void);
    }

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    unsafe fn sel(name: &str) -> Sel {
        let c = CString::new(name).unwrap();
        sel_registerName(c.as_ptr())
    }

    unsafe fn cls(name: &str) -> Cls {
        let c = CString::new(name).unwrap();
        objc_getClass(c.as_ptr())
    }

    pub fn is_available() -> bool {
        unsafe {
            !cls("CGVirtualDisplay").is_null()
                && !cls("CGVirtualDisplayDescriptor").is_null()
                && !cls("CGVirtualDisplaySettings").is_null()
                && !cls("CGVirtualDisplayMode").is_null()
        }
    }

    pub struct MacVirtualDisplay {
        display_obj: Id,
    }

    unsafe impl Send for MacVirtualDisplay {}
    unsafe impl Sync for MacVirtualDisplay {}

    impl MacVirtualDisplay {
        /// Create a real userspace macOS virtual extended monitor (`CGVirtualDisplay`) with zero drivers.
        pub fn create(width: u32, height: u32, fps: u32) -> Result<Self, CaptureError> {
            if !is_available() {
                return Err(CaptureError::VirtualDisplayUnavailable(
                    "CGVirtualDisplay 不可用".into(),
                ));
            }
            unsafe {
                let send_ptr = objc_msgSend as *const ();
                let msg0: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(send_ptr);
                let msg0_void: unsafe extern "C" fn(Id, Sel) = std::mem::transmute(send_ptr);
                let msg1_id: unsafe extern "C" fn(Id, Sel, Id) -> Id = std::mem::transmute(send_ptr);
                let msg1_void_id: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(send_ptr);
                let msg1_void_u32: unsafe extern "C" fn(Id, Sel, u32) = std::mem::transmute(send_ptr);
                let msg1_void_size: unsafe extern "C" fn(Id, Sel, CGSize) = std::mem::transmute(send_ptr);
                let msg1_u8_id: unsafe extern "C" fn(Id, Sel, Id) -> u8 = std::mem::transmute(send_ptr);
                let msg_mode_init: unsafe extern "C" fn(Id, Sel, u32, u32, f64) -> Id =
                    std::mem::transmute(send_ptr);

                let alloc_sel = sel("alloc");
                let init_sel = sel("init");
                let release_sel = sel("release");

                // 1. Descriptor
                let desc = msg0(msg0(cls("CGVirtualDisplayDescriptor"), alloc_sel), init_sel);
                if desc.is_null() {
                    return Err(CaptureError::VirtualDisplayUnavailable("descriptor alloc failed".into()));
                }
                let cname = CString::new("CrossLink Sidecar").unwrap();
                let cf_name = CFStringCreateWithCString(null(), cname.as_ptr(), K_CF_STRING_ENCODING_UTF8);
                msg1_void_id(desc, sel("setName:"), cf_name);
                msg1_void_u32(desc, sel("setMaxPixelsWide:"), width.max(640));
                msg1_void_u32(desc, sel("setMaxPixelsHigh:"), height.max(480));
                msg1_void_size(desc, sel("setSizeInMillimeters:"), CGSize { width: 527.0, height: 296.0 });
                msg1_void_u32(desc, sel("setVendorID:"), 0x1E6D);
                msg1_void_u32(desc, sel("setProductID:"), 0x5B11);
                msg1_void_u32(desc, sel("setSerialNum:"), 0x0001);

                // 2. Display
                let disp_alloc = msg0(cls("CGVirtualDisplay"), alloc_sel);
                let display_obj = msg1_id(disp_alloc, sel("initWithDescriptor:"), desc);
                CFRelease(cf_name);
                msg0_void(desc, release_sel);

                if display_obj.is_null() {
                    return Err(CaptureError::VirtualDisplayUnavailable(
                        "CGVirtualDisplay initWithDescriptor returned null".into(),
                    ));
                }

                // 3. Mode & Settings
                let mode_alloc = msg0(cls("CGVirtualDisplayMode"), alloc_sel);
                let mode = msg_mode_init(
                    mode_alloc,
                    sel("initWithWidth:height:refreshRate:"),
                    width.max(640),
                    height.max(480),
                    fps.clamp(24, 60) as f64,
                );
                let modes_arr = msg1_id(cls("NSArray"), sel("arrayWithObject:"), mode);
                let settings = msg0(msg0(cls("CGVirtualDisplaySettings"), alloc_sel), init_sel);
                msg1_void_id(settings, sel("setModes:"), modes_arr);
                msg1_void_u32(settings, sel("setHiDPI:"), 0);

                let applied = msg1_u8_id(display_obj, sel("applySettings:"), settings) != 0;
                msg0_void(mode, release_sel);
                msg0_void(settings, release_sel);

                if !applied {
                    msg0_void(display_obj, release_sel);
                    return Err(CaptureError::VirtualDisplayUnavailable(
                        "CGVirtualDisplay applySettings returned false".into(),
                    ));
                }

                Ok(Self { display_obj })
            }
        }
    }

    impl Drop for MacVirtualDisplay {
        fn drop(&mut self) {
            if !self.display_obj.is_null() {
                unsafe {
                    let msg0_void: unsafe extern "C" fn(Id, Sel) =
                        std::mem::transmute(objc_msgSend as *const ());
                    msg0_void(self.display_obj, sel("release"));
                    self.display_obj = null_mut();
                }
            }
        }
    }
}

// =========================================================================
// Linux X11 Screen Capture
// =========================================================================

#[cfg(target_os = "linux")]
mod linux_capture {
    use super::{
        downscale_bgra_strided_to_rgb, encode_bgra_strided_fast_png, encode_rgb_jpeg, CaptureError,
        CaptureScratch, CapturedFrame, SnipCaptureResult,
    };
    use crosslink_protocol::MonitorRect;
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt as XprotoExt, ImageFormat};
    use x11rb::rust_connection::RustConnection;

    pub fn capture_rect_jpeg(
        mon: &MonitorRect,
        monitor_index: u32,
        max_w: u32,
        jpeg_quality: u8,
        scratch: &mut CaptureScratch,
    ) -> Result<CapturedFrame, CaptureError> {
        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| CaptureError::Failed(format!("X11 connect failed: {e}")))?;
        let root = conn.setup().roots[screen_num].root;
        let w = mon.width.max(1) as u16;
        let h = mon.height.max(1) as u16;
        let reply = conn
            .get_image(ImageFormat::Z_PIXMAP, root, mon.x as i16, mon.y as i16, w, h, !0)
            .map_err(|e| CaptureError::Failed(format!("X11 get_image failed: {e}")))?
            .reply()
            .map_err(|e| CaptureError::Failed(format!("X11 get_image reply failed: {e}")))?;

        let (dst_w, dst_h) = downscale_bgra_strided_to_rgb(
            &reply.data,
            w as usize,
            h as usize,
            (w as usize) * 4,
            max_w,
            &mut scratch.rgb,
        );
        let jpeg_bytes = encode_rgb_jpeg(&scratch.rgb, dst_w, dst_h, jpeg_quality)?;
        Ok(CapturedFrame {
            monitor_index,
            width: dst_w,
            height: dst_h,
            jpeg_bytes,
        })
    }

    pub fn capture_rect_png(
        mon: &MonitorRect,
        monitor_index: u32,
    ) -> Result<SnipCaptureResult, CaptureError> {
        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| CaptureError::Failed(format!("X11 connect failed: {e}")))?;
        let root = conn.setup().roots[screen_num].root;
        let w = mon.width.max(1) as u16;
        let h = mon.height.max(1) as u16;
        let reply = conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                root,
                mon.x as i16,
                mon.y as i16,
                w,
                h,
                !0,
            )
            .map_err(|e| CaptureError::Failed(format!("X11 get_image failed: {e}")))?
            .reply()
            .map_err(|e| CaptureError::Failed(format!("X11 get_image reply failed: {e}")))?;

        let png_bytes = encode_bgra_strided_fast_png(
            &reply.data,
            w as usize,
            h as usize,
            (w as usize) * 4,
        )?;
        Ok(SnipCaptureResult {
            monitor_index,
            monitor_x: mon.x,
            monitor_y: mon.y,
            monitor_width: w as i32,
            monitor_height: h as i32,
            pixel_width: w as u32,
            pixel_height: h as u32,
            png_bytes,
        })
    }
}
