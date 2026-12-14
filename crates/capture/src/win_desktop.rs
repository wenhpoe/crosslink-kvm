use crate::{
    downscale_bgra_strided_to_rgb, encode_rgb_jpeg, CaptureError, CapturedFrame,
    DesktopCaptureOutcome,
};
use crosslink_input::DesktopOutput;
use crosslink_protocol::MonitorRect;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use tracing::{debug, warn};
use windows::core::{w, Interface, HRESULT, PWSTR};
use windows::Win32::Foundation::{HMODULE, RECT, S_FALSE, S_OK};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat32bppBGR,
    IWICImagingFactory, WICBitmapEncoderNoCache, WICJpegYCrCbSubsampling420,
};
use windows::Win32::System::Com::StructuredStorage::PROPBAG2;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IStream, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED, STREAM_SEEK_CUR,
};
use windows::Win32::System::Variant::VARIANT;
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    SRCCOPY,
};

const MAX_DESKTOP_WIDTH: u32 = 1920;
const INITIAL_WIC_SCRATCH: usize = 1024 * 1024;
const MAX_WIC_SCRATCH: usize = 8 * 1024 * 1024;

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            should_uninit: hr == S_OK || hr == S_FALSE,
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

/// Hardware-SIMD Windows Imaging Component (WIC) JPEG encoder writing directly from 32bpp BGRA
/// into a reusable memory scratch buffer with 4:2:0 chroma subsampling (~8x faster than scalar Rust).
pub(crate) struct WicJpegEncoder {
    factory: IWICImagingFactory,
    scratch: Vec<u8>,
    // MUST be the last field so `CoUninitialize` runs AFTER `factory` is released.
    _com: ComGuard,
}

impl WicJpegEncoder {
    pub(crate) fn new() -> Result<Self, CaptureError> {
        let com = ComGuard::init();
        let factory: IWICImagingFactory = unsafe {
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| CaptureError::Failed(format!("WIC factory init failed: {e}")))?
        };
        Ok(Self {
            factory,
            scratch: vec![0u8; INITIAL_WIC_SCRATCH],
            _com: com,
        })
    }

    pub(crate) fn encode_bgra(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
        stride: u32,
        quality: u8,
    ) -> Result<Vec<u8>, CaptureError> {
        if width == 0 || height == 0 {
            return Err(CaptureError::Failed("Empty frame dimensions".into()));
        }
        let min_len = (stride as usize).saturating_mul(height as usize);
        if bgra.len() < min_len {
            return Err(CaptureError::Failed("BGRA buffer shorter than stride * height".into()));
        }
        let q = (quality.clamp(30, 95) as f32) / 100.0;

        loop {
            match self.try_encode_into_scratch(bgra, width, height, stride, q) {
                Ok(bytes) => return Ok(bytes),
                Err(_) if self.scratch.len() < MAX_WIC_SCRATCH => {
                    let next_len = (self.scratch.len() * 2).min(MAX_WIC_SCRATCH);
                    self.scratch.resize(next_len, 0);
                }
                Err(e) => {
                    return Err(CaptureError::Failed(format!("WIC JPEG encode failed: {e}")));
                }
            }
        }
    }

    fn try_encode_into_scratch(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
        stride: u32,
        quality: f32,
    ) -> windows::core::Result<Vec<u8>> {
        unsafe {
            let wic_stream = self.factory.CreateStream()?;
            wic_stream.InitializeFromMemory(&mut self.scratch)?;
            let istream: IStream = wic_stream.cast()?;
            let encoder = self
                .factory
                .CreateEncoder(&GUID_ContainerFormatJpeg, null())?;
            encoder.Initialize(&istream, WICBitmapEncoderNoCache)?;

            let mut frame = None;
            let mut props = None;
            encoder.CreateNewFrame(&mut frame, &mut props)?;
            let frame = frame.ok_or_else(|| windows::core::Error::from(HRESULT(-1)))?;
            let props = props.ok_or_else(|| windows::core::Error::from(HRESULT(-1)))?;

            let prop_names = [
                PROPBAG2 {
                    pstrName: PWSTR(w!("ImageQuality").as_ptr() as *mut u16),
                    ..Default::default()
                },
                PROPBAG2 {
                    pstrName: PWSTR(w!("JpegYCrCbSubsampling").as_ptr() as *mut u16),
                    ..Default::default()
                },
            ];
            let prop_vals = [
                VARIANT::from(quality),
                VARIANT::from(WICJpegYCrCbSubsampling420.0 as u8),
            ];
            props.Write(2, prop_names.as_ptr(), prop_vals.as_ptr())?;

            frame.Initialize(&props)?;
            frame.SetSize(width, height)?;
            let mut fmt = GUID_WICPixelFormat32bppBGR;
            frame.SetPixelFormat(&mut fmt)?;
            frame.WritePixels(height, stride, &bgra[..(stride as usize) * (height as usize)])?;
            frame.Commit()?;
            encoder.Commit()?;

            let mut pos = 0u64;
            istream.Seek(0, STREAM_SEEK_CUR, Some(&mut pos))?;
            Ok(self.scratch[..pos as usize].to_vec())
        }
    }
}

/// Fast zero-division fixed-point BGRA -> BGRA downscaler (used only when `src_w > max_w`, e.g. 4K -> 1080p).
pub(crate) fn downscale_bgra_strided_to_bgra(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    stride: usize,
    max_w: u32,
    dst: &mut Vec<u8>,
) -> (u32, u32) {
    let dst_w = max_w.max(1) as usize;
    let scale = max_w as f64 / src_w.max(1) as f64;
    let dst_h = ((src_h as f64 * scale).round() as usize).max(1);
    dst.resize(dst_w * dst_h * 4, 0);

    let x_step = (((src_w as u64) << 16) / (dst_w as u64)).max(1);
    let y_step = (((src_h as u64) << 16) / (dst_h as u64)).max(1);
    let stride = stride.max(src_w * 4);

    let mut sy_fp: u64 = 0;
    for dy in 0..dst_h {
        let sy = ((sy_fp >> 16) as usize).min(src_h - 1);
        sy_fp += y_step;
        let src_row_off = sy * stride;
        let dst_row_off = dy * dst_w * 4;
        let Some(src_row) = bgra.get(src_row_off..src_row_off + src_w * 4) else {
            break;
        };
        let dst_row = &mut dst[dst_row_off..dst_row_off + dst_w * 4];

        let mut sx_fp: u64 = 0;
        for dst_px in dst_row.chunks_exact_mut(4) {
            let sx = ((sx_fp >> 16) as usize).min(src_w - 1);
            sx_fp += x_step;
            let sp = sx * 4;
            dst_px.copy_from_slice(&src_row[sp..sp + 4]);
        }
    }
    (dst_w as u32, dst_h as u32)
}

fn encode_bgra_frame(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    stride: usize,
    max_w: u32,
    jpeg_quality: u8,
    wic: &mut Option<WicJpegEncoder>,
    scaled_bgra: &mut Vec<u8>,
    fallback_rgb: &mut Vec<u8>,
) -> Result<(u32, u32, Vec<u8>), CaptureError> {
    if let Some(enc) = wic.as_mut() {
        let res = if src_w as u32 > max_w {
            let (dw, dh) = downscale_bgra_strided_to_bgra(
                bgra,
                src_w,
                src_h,
                stride,
                max_w,
                scaled_bgra,
            );
            enc.encode_bgra(scaled_bgra, dw, dh, dw * 4, jpeg_quality)
                .map(|bytes| (dw, dh, bytes))
        } else {
            enc.encode_bgra(bgra, src_w as u32, src_h as u32, stride as u32, jpeg_quality)
                .map(|bytes| (src_w as u32, src_h as u32, bytes))
        };
        if let Ok(ok) = res {
            return Ok(ok);
        }
        warn!("WIC JPEG encoding failed, falling back to software encoder");
        *wic = None;
    }

    let (dst_w, dst_h) = downscale_bgra_strided_to_rgb(
        bgra,
        src_w,
        src_h,
        stride,
        max_w,
        fallback_rgb,
    );
    let jpeg = encode_rgb_jpeg(fallback_rgb, dst_w, dst_h, jpeg_quality)?;
    Ok((dst_w, dst_h, jpeg))
}

/// Fast 128-bit frame fingerprint over BGRA pixels (used only on GDI fallback to detect static screens).
fn hash_bgra_128(bgra: &[u8]) -> (u64, u64) {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x9e37_79b9_7f4a_7c15;
    let chunks = bgra.chunks_exact(16);
    let rem = chunks.remainder();
    for c in chunks {
        let a = u64::from_ne_bytes(c[0..8].try_into().unwrap());
        let b = u64::from_ne_bytes(c[8..16].try_into().unwrap());
        h1 = (h1 ^ a).wrapping_mul(0x1000_0000_01b3);
        h2 = (h2.rotate_left(13) ^ b).wrapping_mul(0x9e37_79b1_85eb_ca87);
    }
    for &byte in rem {
        h1 = (h1 ^ byte as u64).wrapping_mul(0x1000_0000_01b3);
    }
    (h1, h2)
}

// =========================================================================
// DXGI Desktop Duplication Backend (GPU-direct, VSync-driven, zero DWM stall)
// =========================================================================

struct FrameReleaseGuard(IDXGIOutputDuplication);
impl Drop for FrameReleaseGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ReleaseFrame();
        }
    }
}

struct UnmapGuard<'a> {
    ctx: &'a ID3D11DeviceContext,
    tex: &'a ID3D11Texture2D,
}
impl Drop for UnmapGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            self.ctx.Unmap(self.tex, 0);
        }
    }
}

enum DxgiAttempt {
    Frame(CapturedFrame),
    Unchanged,
    NeedInitialFallback,
    Lost(String),
}

struct DxgiDuplicator {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    staging_w: u32,
    staging_h: u32,
}

impl DxgiDuplicator {
    fn create_for_monitor(mon: &MonitorRect) -> Result<Self, CaptureError> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()
                .map_err(|e| CaptureError::Failed(format!("CreateDXGIFactory1 failed: {e}")))?;

            let target = RECT {
                left: mon.x,
                top: mon.y,
                right: mon.x + mon.width,
                bottom: mon.y + mon.height,
            };

            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                adapter_idx += 1;
                let mut output_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(output_idx) {
                    output_idx += 1;
                    let Ok(desc) = output.GetDesc() else {
                        continue;
                    };
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let r = desc.DesktopCoordinates;
                    if r.left != target.left
                        || r.top != target.top
                        || r.right != target.right
                        || r.bottom != target.bottom
                    {
                        continue;
                    }
                    let Ok(output1) = output.cast::<IDXGIOutput1>() else {
                        continue;
                    };
                    if let Ok(dup) = Self::init_on_adapter(&adapter, &output1) {
                        debug!(
                            "DXGI Desktop Duplication initialized for {}x{} at ({},{})",
                            mon.width, mon.height, mon.x, mon.y
                        );
                        return Ok(dup);
                    }
                }
            }
            Err(CaptureError::Failed(
                "No matching DXGI output available for duplication".into(),
            ))
        }
    }

    unsafe fn init_on_adapter(
        adapter: &IDXGIAdapter1,
        output1: &IDXGIOutput1,
    ) -> windows::core::Result<Self> {
        let feature_levels = [D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device = device.ok_or_else(|| windows::core::Error::from(HRESULT(-1)))?;
        let context = context.ok_or_else(|| windows::core::Error::from(HRESULT(-1)))?;
        let duplication = output1.DuplicateOutput(&device)?;
        Ok(Self {
            device,
            context,
            duplication,
            staging: None,
            staging_w: 0,
            staging_h: 0,
        })
    }

    fn ensure_staging(&mut self, width: u32, height: u32) -> windows::core::Result<()> {
        if self.staging.is_some() && self.staging_w == width && self.staging_h == height {
            return Ok(());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex = None;
        unsafe {
            self.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
        }
        self.staging = tex;
        self.staging_w = width;
        self.staging_h = height;
        Ok(())
    }

    fn acquire_and_encode(
        &mut self,
        wait_ms: u32,
        max_w: u32,
        jpeg_quality: u8,
        wic: &mut Option<WicJpegEncoder>,
        scaled_bgra: &mut Vec<u8>,
        fallback_rgb: &mut Vec<u8>,
        has_first_frame: bool,
    ) -> DxgiAttempt {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            let res = self.duplication.AcquireNextFrame(wait_ms, &mut info, &mut resource);
            if let Err(err) = res {
                if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return if has_first_frame {
                        DxgiAttempt::Unchanged
                    } else {
                        DxgiAttempt::NeedInitialFallback
                    };
                }
                if err.code() == DXGI_ERROR_ACCESS_LOST {
                    return DxgiAttempt::Lost("DXGI_ERROR_ACCESS_LOST".into());
                }
                return DxgiAttempt::Lost(format!("AcquireNextFrame failed: {err}"));
            }

            let release_guard = FrameReleaseGuard(self.duplication.clone());

            // If we already sent at least one full frame and DWM reported zero desktop surface
            // presentation updates (e.g. hardware cursor move only), skip GPU readback & encode!
            if has_first_frame && info.LastPresentTime == 0 {
                return DxgiAttempt::Unchanged;
            }

            let Some(resource) = resource else {
                return DxgiAttempt::Lost("AcquireNextFrame returned null resource".into());
            };
            let Ok(tex) = resource.cast::<ID3D11Texture2D>() else {
                return DxgiAttempt::Lost("Failed to cast desktop resource to ID3D11Texture2D".into());
            };
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            if desc.Width == 0 || desc.Height == 0 || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return DxgiAttempt::Lost(format!(
                    "Unsupported DXGI surface {}x{} fmt={:?}",
                    desc.Width, desc.Height, desc.Format
                ));
            }
            if let Err(e) = self.ensure_staging(desc.Width, desc.Height) {
                return DxgiAttempt::Lost(format!("CreateTexture2D staging failed: {e}"));
            }
            let Some(staging) = self.staging.as_ref() else {
                return DxgiAttempt::Lost("Staging texture missing".into());
            };

            self.context.CopyResource(staging, &tex);
            // Release DWM desktop frame immediately before CPU map & JPEG encoding!
            drop(release_guard);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if let Err(e) = self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) {
                return DxgiAttempt::Lost(format!("Staging texture Map failed: {e}"));
            }
            let _unmap = UnmapGuard {
                ctx: &self.context,
                tex: staging,
            };
            if mapped.pData.is_null() {
                return DxgiAttempt::Lost("Mapped pData is null".into());
            }

            let stride = mapped.RowPitch as usize;
            let byte_len = stride.saturating_mul(desc.Height as usize);
            let bgra = std::slice::from_raw_parts(mapped.pData as *const u8, byte_len);

            match encode_bgra_frame(
                bgra,
                desc.Width as usize,
                desc.Height as usize,
                stride,
                max_w,
                jpeg_quality,
                wic,
                scaled_bgra,
                fallback_rgb,
            ) {
                Ok((width, height, jpeg_bytes)) => DxgiAttempt::Frame(CapturedFrame {
                    monitor_index: 0,
                    width,
                    height,
                    jpeg_bytes,
                }),
                Err(e) => DxgiAttempt::Lost(e.to_string()),
            }
        }
    }
}

// =========================================================================
// Persistent GDI DIBSection Backend (Zero-alloc fallback, no GetDIBits copy)
// =========================================================================

struct GdiDibCapturer {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *const u8,
    width: i32,
    height: i32,
    last_hash: Option<(u64, u64)>,
}

impl GdiDibCapturer {
    fn new(width: i32, height: i32) -> Result<Self, CaptureError> {
        let w = width.max(1);
        let h = height.max(1);
        unsafe {
            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return Err(CaptureError::Failed("GetDC(NULL) returned null".into()));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            ReleaseDC(null_mut(), screen_dc);
            if mem_dc.is_null() {
                return Err(CaptureError::Failed("CreateCompatibleDC failed".into()));
            }

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h; // Top-down 32bpp BGRA
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;

            let mut bits: *mut c_void = null_mut();
            let bitmap = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                DeleteDC(mem_dc);
                return Err(CaptureError::Failed("CreateDIBSection failed".into()));
            }
            let old_obj = SelectObject(mem_dc, bitmap);
            Ok(Self {
                mem_dc,
                bitmap,
                old_obj,
                bits: bits as *const u8,
                width: w,
                height: h,
                last_hash: None,
            })
        }
    }

    fn capture_bgra(&mut self, mon: &MonitorRect) -> Result<&[u8], CaptureError> {
        unsafe {
            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return Err(CaptureError::Failed("GetDC(NULL) returned null".into()));
            }
            let ok = BitBlt(
                self.mem_dc,
                0,
                0,
                self.width,
                self.height,
                screen_dc,
                mon.x,
                mon.y,
                SRCCOPY,
            );
            ReleaseDC(null_mut(), screen_dc);
            if ok == 0 {
                return Err(CaptureError::Failed("BitBlt failed".into()));
            }
            let len = (self.width as usize) * (self.height as usize) * 4;
            Ok(std::slice::from_raw_parts(self.bits, len))
        }
    }
}

impl Drop for GdiDibCapturer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.old_obj);
            DeleteObject(self.bitmap);
            DeleteDC(self.mem_dc);
        }
    }
}

// =========================================================================
// Persistent Headless Desktop Capturer (DXGI primary + GDI DIBSection fallback)
// =========================================================================

pub struct DesktopCapturer {
    output: DesktopOutput,
    dxgi: Option<DxgiDuplicator>,
    gdi: Option<GdiDibCapturer>,
    wic: Option<WicJpegEncoder>,
    scaled_bgra: Vec<u8>,
    fallback_rgb: Vec<u8>,
    has_first_frame: bool,
    next_dxgi_retry: Option<Instant>,
}

impl DesktopCapturer {
    pub fn new(output: DesktopOutput) -> Result<Self, CaptureError> {
        validate_output(&output)?;
        let wic = match WicJpegEncoder::new() {
            Ok(enc) => Some(enc),
            Err(e) => {
                warn!("WIC encoder unavailable, using software JPEG fallback: {e}");
                None
            }
        };
        let (dxgi, next_dxgi_retry) = match DxgiDuplicator::create_for_monitor(&output.monitor) {
            Ok(d) => (Some(d), None),
            Err(e) => {
                debug!("DXGI Desktop Duplication unavailable ({e}), using persistent GDI DIBSection");
                (None, Some(Instant::now() + Duration::from_secs(3)))
            }
        };
        Ok(Self {
            output,
            wic,
            dxgi,
            gdi: None,
            scaled_bgra: Vec::new(),
            fallback_rgb: Vec::new(),
            has_first_frame: false,
            next_dxgi_retry,
        })
    }

    pub fn is_dxgi_active(&self) -> bool {
        self.dxgi.is_some()
    }

    /// Capture the next desktop frame, returning `Unchanged` when pixels have not changed since
    /// the previous encoded frame. Always re-verifies `desktop_output()` so a display hotplug
    /// can never silently redirect capture to a different monitor.
    pub fn capture_next(
        &mut self,
        wait_ms: u32,
        jpeg_quality: u8,
    ) -> Result<DesktopCaptureOutcome, CaptureError> {
        validate_output(&self.output)?;

        // Periodically retry DXGI if it was temporarily lost (e.g. UAC / mode switch).
        if self.dxgi.is_none()
            && self
                .next_dxgi_retry
                .is_some_and(|retry_at| Instant::now() >= retry_at)
        {
            match DxgiDuplicator::create_for_monitor(&self.output.monitor) {
                Ok(d) => {
                    self.dxgi = Some(d);
                    self.next_dxgi_retry = None;
                }
                Err(_) => {
                    self.next_dxgi_retry = Some(Instant::now() + Duration::from_secs(5));
                }
            }
        }

        if let Some(dxgi) = self.dxgi.as_mut() {
            match dxgi.acquire_and_encode(
                wait_ms,
                MAX_DESKTOP_WIDTH,
                jpeg_quality,
                &mut self.wic,
                &mut self.scaled_bgra,
                &mut self.fallback_rgb,
                self.has_first_frame,
            ) {
                DxgiAttempt::Frame(frame) => {
                    if crosslink_input::desktop_output().as_ref() != Some(&self.output) {
                        return Err(CaptureError::Failed("显示输出已改变".into()));
                    }
                    self.has_first_frame = true;
                    return Ok(DesktopCaptureOutcome::Frame(frame));
                }
                DxgiAttempt::Unchanged => {
                    return Ok(DesktopCaptureOutcome::Unchanged);
                }
                DxgiAttempt::NeedInitialFallback => {
                    // Desktop is completely static right on session start — grab initial frame via GDI!
                }
                DxgiAttempt::Lost(reason) => {
                    debug!("DXGI duplication lost ({reason}), falling back to persistent GDI");
                    self.dxgi = None;
                    self.next_dxgi_retry = Some(Instant::now() + Duration::from_secs(2));
                    if crosslink_input::desktop_output().as_ref() != Some(&self.output) {
                        return Err(CaptureError::Failed("显示输出已改变".into()));
                    }
                }
            }
        }

        self.capture_via_gdi(jpeg_quality)
    }

    fn capture_via_gdi(&mut self, jpeg_quality: u8) -> Result<DesktopCaptureOutcome, CaptureError> {
        let mon = &self.output.monitor;
        let w = mon.width.max(1);
        let h = mon.height.max(1);
        if self
            .gdi
            .as_ref()
            .is_none_or(|g| g.width != w || g.height != h)
        {
            self.gdi = Some(GdiDibCapturer::new(w, h)?);
        }
        let gdi = self.gdi.as_mut().unwrap();
        let prev_hash = gdi.last_hash;
        let bgra = gdi.capture_bgra(mon)?;
        if crosslink_input::desktop_output().as_ref() != Some(&self.output) {
            return Err(CaptureError::Failed("显示输出已改变".into()));
        }

        let hash = hash_bgra_128(bgra);
        if self.has_first_frame && prev_hash == Some(hash) {
            return Ok(DesktopCaptureOutcome::Unchanged);
        }

        let (dst_w, dst_h, jpeg_bytes) = encode_bgra_frame(
            bgra,
            w as usize,
            h as usize,
            (w as usize) * 4,
            MAX_DESKTOP_WIDTH,
            jpeg_quality,
            &mut self.wic,
            &mut self.scaled_bgra,
            &mut self.fallback_rgb,
        )?;
        gdi.last_hash = Some(hash);
        self.has_first_frame = true;
        Ok(DesktopCaptureOutcome::Frame(CapturedFrame {
            monitor_index: 0,
            width: dst_w,
            height: dst_h,
            jpeg_bytes,
        }))
    }
}

fn validate_output(output: &DesktopOutput) -> Result<(), CaptureError> {
    let mon = &output.monitor;
    if !(2..=8192).contains(&mon.width)
        || !(2..=8192).contains(&mon.height)
        || mon.width * mon.height > 16_777_216
        || crosslink_input::desktop_output().as_ref() != Some(output)
    {
        return Err(CaptureError::Failed("显示输出已改变或分辨率不支持".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wic_encodes_strided_bgra_and_downscales_valid_jpeg() {
        let mut wic = WicJpegEncoder::new().expect("WIC encoder init");
        // Test non-16-aligned width with padded DXGI-like RowPitch (stride > width * 4)
        let w = 1366u32;
        let h = 768u32;
        let stride = 5632u32; // 256-byte aligned pitch > 1366 * 4 (5464)
        let mut bgra = vec![0u8; (stride as usize) * (h as usize)];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let p = y * (stride as usize) + x * 4;
                bgra[p] = (x & 0xFF) as u8;
                bgra[p + 1] = (y & 0xFF) as u8;
                bgra[p + 2] = ((x + y) & 0xFF) as u8;
                bgra[p + 3] = 255;
            }
        }
        let jpeg = wic.encode_bgra(&bgra, w, h, stride, 76).expect("WIC encode");
        let dims = image::ImageReader::with_format(
            std::io::Cursor::new(&jpeg),
            image::ImageFormat::Jpeg,
        )
        .into_dimensions()
        .expect("JPEG header dims");
        assert_eq!(dims, (w, h));

        // Test 4K -> 1080p downscale path
        let mut scaled = Vec::new();
        let (dw, dh) = downscale_bgra_strided_to_bgra(&bgra, w as usize, h as usize, stride as usize, 640, &mut scaled);
        assert_eq!(dw, 640);
        assert_eq!(dh, 360);
        let jpeg_small = wic.encode_bgra(&scaled, dw, dh, dw * 4, 72).expect("WIC scaled encode");
        let dims_small = image::ImageReader::with_format(
            std::io::Cursor::new(&jpeg_small),
            image::ImageFormat::Jpeg,
        )
        .into_dimensions()
        .expect("scaled JPEG dims");
        assert_eq!(dims_small, (640, 360));
    }

    #[test]
    fn frame_hash_detects_single_pixel_change() {
        let mut buf = vec![42u8; 1920 * 1080 * 4];
        let h1 = hash_bgra_128(&buf);
        buf[1920 * 500 * 4 + 123 * 4] ^= 1;
        let h2 = hash_bgra_128(&buf);
        assert_ne!(h1, h2);
    }
}
