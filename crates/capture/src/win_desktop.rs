use crate::win_h264::{compute_stream_dims, default_lan_bitrate, MfH264Encoder};
use crate::{
    downscale_bgra_strided_to_rgb, encode_rgb_jpeg, CaptureError, DesktopCaptureConfig,
    DesktopCaptureOutcome, DesktopFramePayload,
};
use crosslink_input::DesktopOutput;
use crosslink_protocol::MonitorRect;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use tracing::{debug, warn};
use windows::core::{w, Interface, HRESULT, PWSTR};
use windows::Win32::Foundation::{E_FAIL, HMODULE, RECT, S_FALSE, S_OK};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
    IWICImagingFactory, WICBitmapEncoderNoCache, WICJpegYCrCbSubsampling420,
    WICJpegYCrCbSubsampling444,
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

const INITIAL_WIC_SCRATCH: usize = 1024 * 1024;
const MAX_WIC_SCRATCH: usize = 8 * 1024 * 1024;
/// Wait this long after the last pixel motion before sending a single 4:4:4 sharp still frame.
const STILL_SHARPEN_DELAY: Duration = Duration::from_millis(180);
const STILL_SHARPEN_QUALITY: u8 = 90;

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

/// Pack strided 32bpp BGRA into 4-byte-aligned 24bpp BGR required by Windows WIC JPEG Encoder.
/// WIC's JPEG encoder silently negotiates `GUID_WICPixelFormat32bppBGR` down to `24bppBGR`, so
/// feeding 32bpp BGRA directly would cause 4/3 channel misalignment stripes!
fn pack_bgra_to_bgr24(
    bgra: &[u8],
    width: usize,
    height: usize,
    src_stride: usize,
    dst: &mut Vec<u8>,
) -> usize {
    let dst_stride = (width * 3 + 3) & !3;
    dst.resize(dst_stride * height, 0);
    let src_row_bytes = width * 4;
    let dst_row_bytes = width * 3;
    for y in 0..height {
        let src_start = y * src_stride;
        let Some(src_row) = bgra.get(src_start..src_start + src_row_bytes) else {
            break;
        };
        let dst_row = &mut dst[y * dst_stride..y * dst_stride + dst_row_bytes];
        for (px, out) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(3)) {
            out[0] = px[0]; // B
            out[1] = px[1]; // G
            out[2] = px[2]; // R
        }
    }
    dst_stride
}

/// Hardware-SIMD Windows Imaging Component (WIC) JPEG encoder writing strictly validated 24bpp BGR
/// into a reusable memory scratch buffer (supports both 4:4:4 sharp text and 4:2:0 compact modes).
pub(crate) struct WicJpegEncoder {
    factory: IWICImagingFactory,
    bgr24: Vec<u8>,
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
            bgr24: Vec::new(),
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
        subsampling_444: bool,
    ) -> Result<Vec<u8>, CaptureError> {
        if width == 0 || height == 0 {
            return Err(CaptureError::Failed("Empty frame dimensions".into()));
        }
        let min_len = (stride as usize).saturating_mul(height as usize);
        if bgra.len() < min_len {
            return Err(CaptureError::Failed(
                "BGRA buffer shorter than stride * height".into(),
            ));
        }

        let bgr_stride = pack_bgra_to_bgr24(
            bgra,
            width as usize,
            height as usize,
            stride as usize,
            &mut self.bgr24,
        ) as u32;
        let q = (quality.clamp(30, 95) as f32) / 100.0;

        loop {
            match self.try_encode_bgr24(width, height, bgr_stride, q, subsampling_444) {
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

    fn try_encode_bgr24(
        &mut self,
        width: u32,
        height: u32,
        bgr_stride: u32,
        quality: f32,
        subsampling_444: bool,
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

            let subsampling = if subsampling_444 {
                WICJpegYCrCbSubsampling444.0 as u8
            } else {
                WICJpegYCrCbSubsampling420.0 as u8
            };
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
            let prop_vals = [VARIANT::from(quality), VARIANT::from(subsampling)];
            props.Write(2, prop_names.as_ptr(), prop_vals.as_ptr())?;

            frame.Initialize(&props)?;
            frame.SetSize(width, height)?;
            let mut fmt = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut fmt)?;
            // Strict guard: never feed mismatched pixel layout if WIC negotiated another format.
            if fmt != GUID_WICPixelFormat24bppBGR {
                return Err(windows::core::Error::from(E_FAIL));
            }
            let total_bytes = (bgr_stride as usize) * (height as usize);
            frame.WritePixels(height, bgr_stride, &self.bgr24[..total_bytes])?;
            frame.Commit()?;
            encoder.Commit()?;

            let mut pos = 0u64;
            istream.Seek(0, STREAM_SEEK_CUR, Some(&mut pos))?;
            Ok(self.scratch[..pos as usize].to_vec())
        }
    }
}

/// Fast zero-division fixed-point BGRA -> BGRA downscaler (used when `src_w > max_w`).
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
    downscale_bgra_strided_to_exact_bgra(bgra, src_w, src_h, stride, dst_w, dst_h, dst);
    (dst_w as u32, dst_h as u32)
}

fn downscale_bgra_strided_to_exact_bgra(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    stride: usize,
    dst_w: usize,
    dst_h: usize,
    dst: &mut Vec<u8>,
) {
    dst.resize(dst_w * dst_h * 4, 0);
    let x_step = (((src_w as u64) << 16) / (dst_w.max(1) as u64)).max(1);
    let y_step = (((src_h as u64) << 16) / (dst_h.max(1) as u64)).max(1);
    let stride = stride.max(src_w * 4);

    let mut sy_fp: u64 = 0;
    for dy in 0..dst_h {
        let sy = ((sy_fp >> 16) as usize).min(src_h.saturating_sub(1));
        sy_fp += y_step;
        let src_row_off = sy * stride;
        let dst_row_off = dy * dst_w * 4;
        let Some(src_row) = bgra.get(src_row_off..src_row_off + src_w * 4) else {
            break;
        };
        let dst_row = &mut dst[dst_row_off..dst_row_off + dst_w * 4];

        let mut sx_fp: u64 = 0;
        for dst_px in dst_row.chunks_exact_mut(4) {
            let sx = ((sx_fp >> 16) as usize).min(src_w.saturating_sub(1));
            sx_fp += x_step;
            let sp = sx * 4;
            dst_px.copy_from_slice(&src_row[sp..sp + 4]);
        }
    }
}

fn encode_bgra_jpeg_exact(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    stride: usize,
    target_w: u32,
    target_h: u32,
    jpeg_quality: u8,
    subsampling_444: bool,
    wic: &mut Option<WicJpegEncoder>,
    scaled_bgra: &mut Vec<u8>,
    fallback_rgb: &mut Vec<u8>,
) -> Result<(u32, u32, Vec<u8>), CaptureError> {
    let need_scale = src_w as u32 != target_w || src_h as u32 != target_h;
    if let Some(enc) = wic.as_mut() {
        let res = if need_scale {
            downscale_bgra_strided_to_exact_bgra(
                bgra,
                src_w,
                src_h,
                stride,
                target_w as usize,
                target_h as usize,
                scaled_bgra,
            );
            enc.encode_bgra(
                scaled_bgra,
                target_w,
                target_h,
                target_w * 4,
                jpeg_quality,
                subsampling_444,
            )
            .map(|bytes| (target_w, target_h, bytes))
        } else {
            enc.encode_bgra(
                bgra,
                src_w as u32,
                src_h as u32,
                stride as u32,
                jpeg_quality,
                subsampling_444,
            )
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
        target_w,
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

enum DxgiGrab {
    Updated,
    Unchanged,
    NeedInitialFallback,
    Lost(String),
}

struct DxgiDuplicator {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    /// Persistent GPU-local copy of the latest desktop texture (used for zero-copy H.264,
    /// sharp still refresh, and on-demand keyframe re-encode when the desktop is static).
    last_gpu_tex: Option<ID3D11Texture2D>,
    staging: Option<ID3D11Texture2D>,
    tex_w: u32,
    tex_h: u32,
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
        // Prefer VIDEO_SUPPORT so D3D11 VideoProcessor & Media Foundation hardware H.264 can
        // run zero-copy directly on the duplication GPU device; fall back if driver rejects it.
        let primary = D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        );
        if primary.is_err() {
            device = None;
            context = None;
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
        }
        let device = device.ok_or_else(|| windows::core::Error::from(HRESULT(-1)))?;
        let context = context.ok_or_else(|| windows::core::Error::from(HRESULT(-1)))?;
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let duplication = output1.DuplicateOutput(&device)?;
        Ok(Self {
            device,
            context,
            duplication,
            last_gpu_tex: None,
            staging: None,
            tex_w: 0,
            tex_h: 0,
        })
    }

    fn ensure_gpu_copy(&mut self, width: u32, height: u32) -> windows::core::Result<()> {
        if self.last_gpu_tex.is_some() && self.tex_w == width && self.tex_h == height {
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
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex = None;
        unsafe {
            self.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
        }
        self.last_gpu_tex = tex;
        self.staging = None;
        self.tex_w = width;
        self.tex_h = height;
        Ok(())
    }

    fn ensure_staging(&mut self) -> windows::core::Result<()> {
        if self.staging.is_some() {
            return Ok(());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: self.tex_w,
            Height: self.tex_h,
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
        Ok(())
    }

    /// Acquire the next desktop frame from DWM, copy it to `last_gpu_tex`, and immediately release
    /// the DWM surface before any CPU mapping or encoding runs.
    fn acquire_latest(&mut self, wait_ms: u32, has_first_frame: bool) -> DxgiGrab {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            let res = self.duplication.AcquireNextFrame(wait_ms, &mut info, &mut resource);
            if let Err(err) = res {
                if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return if has_first_frame {
                        DxgiGrab::Unchanged
                    } else {
                        DxgiGrab::NeedInitialFallback
                    };
                }
                if err.code() == DXGI_ERROR_ACCESS_LOST {
                    return DxgiGrab::Lost("DXGI_ERROR_ACCESS_LOST".into());
                }
                return DxgiGrab::Lost(format!("AcquireNextFrame failed: {err}"));
            }

            let release_guard = FrameReleaseGuard(self.duplication.clone());

            // Skip pointer-only updates once we already have an initial frame.
            if has_first_frame && info.LastPresentTime == 0 {
                return DxgiGrab::Unchanged;
            }

            let Some(resource) = resource else {
                return DxgiGrab::Lost("AcquireNextFrame returned null resource".into());
            };
            let Ok(tex) = resource.cast::<ID3D11Texture2D>() else {
                return DxgiGrab::Lost("Failed to cast desktop resource to ID3D11Texture2D".into());
            };
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            if desc.Width == 0 || desc.Height == 0 || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return DxgiGrab::Lost(format!(
                    "Unsupported DXGI surface {}x{} fmt={:?}",
                    desc.Width, desc.Height, desc.Format
                ));
            }
            if let Err(e) = self.ensure_gpu_copy(desc.Width, desc.Height) {
                return DxgiGrab::Lost(format!("CreateTexture2D gpu_copy failed: {e}"));
            }
            let Some(gpu_copy) = self.last_gpu_tex.as_ref() else {
                return DxgiGrab::Lost("gpu_copy texture missing".into());
            };

            self.context.CopyResource(gpu_copy, &tex);
            drop(release_guard);
            DxgiGrab::Updated
        }
    }

    /// Map the latest GPU texture to CPU memory (only needed for CPU H.264, JPEG, or sharp still).
    fn with_mapped_last_bgra<R>(
        &mut self,
        f: impl FnOnce(&[u8], usize, usize, usize) -> Result<R, CaptureError>,
    ) -> Result<R, CaptureError> {
        let Some(gpu_tex) = self.last_gpu_tex.as_ref() else {
            return Err(CaptureError::Failed("No cached DXGI frame available".into()));
        };
        let gpu_tex = gpu_tex.clone();
        self.ensure_staging()
            .map_err(|e| CaptureError::Failed(format!("CreateTexture2D staging failed: {e}")))?;
        let staging = self
            .staging
            .as_ref()
            .ok_or_else(|| CaptureError::Failed("Staging texture missing".into()))?;
        unsafe {
            self.context.CopyResource(staging, &gpu_tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| CaptureError::Failed(format!("Staging Map failed: {e}")))?;
            let _unmap = UnmapGuard {
                ctx: &self.context,
                tex: staging,
            };
            if mapped.pData.is_null() {
                return Err(CaptureError::Failed("Mapped pData is null".into()));
            }
            let stride = mapped.RowPitch as usize;
            let byte_len = stride.saturating_mul(self.tex_h as usize);
            let bgra = std::slice::from_raw_parts(mapped.pData as *const u8, byte_len);
            f(bgra, self.tex_w as usize, self.tex_h as usize, stride)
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
            Ok(self.last_bgra())
        }
    }

    fn last_bgra(&self) -> &[u8] {
        let len = (self.width as usize) * (self.height as usize) * 4;
        unsafe { std::slice::from_raw_parts(self.bits, len) }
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
// Persistent Remote-Desktop Capturer (DXGI + GPU/SW H.264 + 4:4:4 Sharp Still)
// =========================================================================

pub struct DesktopCapturer {
    output: DesktopOutput,
    config: DesktopCaptureConfig,
    stream_w: u32,
    stream_h: u32,
    // Declare GPU/MF encoders before WIC so COM/MF teardown order is deterministic.
    h264: Option<MfH264Encoder>,
    dxgi: Option<DxgiDuplicator>,
    gdi: Option<GdiDibCapturer>,
    wic: Option<WicJpegEncoder>,
    scaled_bgra: Vec<u8>,
    fallback_rgb: Vec<u8>,
    started_at: Instant,
    has_first_frame: bool,
    last_motion_at: Option<Instant>,
    still_sent: bool,
    pending_keyframe: bool,
    last_source_was_dxgi: bool,
    next_dxgi_retry: Option<Instant>,
}

impl DesktopCapturer {
    pub fn new(output: DesktopOutput, config: DesktopCaptureConfig) -> Result<Self, CaptureError> {
        validate_output(&output)?;
        let src_w = output.monitor.width.max(2) as u32;
        let src_h = output.monitor.height.max(2) as u32;
        let (stream_w, stream_h) = compute_stream_dims(src_w, src_h, config.max_width, config.max_height);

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

        let h264 = if config.prefer_h264 {
            let d3d_pair = dxgi
                .as_ref()
                .map(|d| (d.device.clone(), d.context.clone()));
            let bitrate = default_lan_bitrate(stream_w, stream_h);
            match MfH264Encoder::new(
                src_w,
                src_h,
                stream_w,
                stream_h,
                config.target_fps.clamp(15, 120) as u32,
                bitrate,
                d3d_pair,
            ) {
                Ok(enc) => Some(enc),
                Err(e) => {
                    warn!("Media Foundation H.264 unavailable ({e}), using sharp 4:4:4 JPEG");
                    None
                }
            }
        } else {
            None
        };

        Ok(Self {
            output,
            config,
            stream_w,
            stream_h,
            h264,
            dxgi,
            gdi: None,
            wic,
            scaled_bgra: Vec::new(),
            fallback_rgb: Vec::new(),
            started_at: Instant::now(),
            has_first_frame: false,
            last_motion_at: None,
            still_sent: false,
            pending_keyframe: false,
            last_source_was_dxgi: false,
            next_dxgi_retry,
        })
    }

    pub fn is_dxgi_active(&self) -> bool {
        self.dxgi.is_some()
    }

    pub fn is_h264_active(&self) -> bool {
        self.h264.is_some()
    }

    pub fn request_keyframe(&mut self) {
        self.pending_keyframe = true;
        if let Some(enc) = self.h264.as_mut() {
            enc.force_keyframe();
        }
    }

    pub fn set_bitrate(&mut self, bps: u32) {
        if let Some(enc) = self.h264.as_mut() {
            enc.set_bitrate(bps);
        }
    }

    fn rebuild_h264(&mut self) {
        if !self.config.prefer_h264 {
            self.h264 = None;
            return;
        }
        let src_w = self.output.monitor.width.max(2) as u32;
        let src_h = self.output.monitor.height.max(2) as u32;
        let d3d_pair = self
            .dxgi
            .as_ref()
            .map(|d| (d.device.clone(), d.context.clone()));
        let bitrate = default_lan_bitrate(self.stream_w, self.stream_h);
        self.h264 = MfH264Encoder::new(
            src_w,
            src_h,
            self.stream_w,
            self.stream_h,
            self.config.target_fps.clamp(15, 120) as u32,
            bitrate,
            d3d_pair,
        )
        .ok();
    }

    /// Capture the next frame. In H.264 mode:
    /// - Motion updates emit zero-latency H.264 Annex-B frames (60 FPS).
    /// - After `STILL_SHARPEN_DELAY` (180ms) of stillness, emits one 4:4:4 sharp still JPEG so
    ///   text is native-display crisp, then returns `Unchanged` until pixels move again.
    /// - Always re-verifies `desktop_output()` so a display hotplug cannot redirect capture.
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
                    self.rebuild_h264();
                }
                Err(_) => {
                    self.next_dxgi_retry = Some(Instant::now() + Duration::from_secs(5));
                }
            }
        }

        // Handle an urgent keyframe request even if the desktop is currently completely static.
        if self.pending_keyframe && self.has_first_frame && self.h264.is_some() {
            if let Some(frame) = self.reencode_cached_keyframe()? {
                self.pending_keyframe = false;
                return Ok(DesktopCaptureOutcome::Frame(frame));
            }
        }

        if let Some(dxgi) = self.dxgi.as_mut() {
            match dxgi.acquire_latest(wait_ms, self.has_first_frame) {
                DxgiGrab::Updated => {
                    if crosslink_input::desktop_output().as_ref() != Some(&self.output) {
                        return Err(CaptureError::Failed("显示输出已改变".into()));
                    }
                    self.last_source_was_dxgi = true;
                    let payload = self.encode_current_dxgi(jpeg_quality)?;
                    if let Some(frame) = payload {
                        self.has_first_frame = true;
                        self.last_motion_at = Some(Instant::now());
                        self.still_sent = !matches!(frame, DesktopFramePayload::H264 { .. });
                        self.pending_keyframe = false;
                        return Ok(DesktopCaptureOutcome::Frame(frame));
                    }
                    return Ok(DesktopCaptureOutcome::Unchanged);
                }
                DxgiGrab::Unchanged => {
                    return self.maybe_emit_sharp_still();
                }
                DxgiGrab::NeedInitialFallback => {
                    // Desktop is static right on session start — grab initial frame via GDI!
                }
                DxgiGrab::Lost(reason) => {
                    debug!("DXGI duplication lost ({reason}), falling back to persistent GDI");
                    self.dxgi = None;
                    self.next_dxgi_retry = Some(Instant::now() + Duration::from_secs(2));
                    if self.h264.as_ref().is_some_and(|e| e.uses_gpu_input()) {
                        self.rebuild_h264();
                    }
                    if crosslink_input::desktop_output().as_ref() != Some(&self.output) {
                        return Err(CaptureError::Failed("显示输出已改变".into()));
                    }
                }
            }
        }

        self.capture_via_gdi(jpeg_quality)
    }

    fn encode_current_dxgi(
        &mut self,
        jpeg_quality: u8,
    ) -> Result<Option<DesktopFramePayload>, CaptureError> {
        let ts_us = self.started_at.elapsed().as_micros() as u64;

        // Tier 1: Zero-CPU-copy GPU DXGI -> D3D11 VideoProcessor NV12 -> Hardware H.264 MFT
        if self.h264.as_ref().is_some_and(|e| e.uses_gpu_input()) {
            let gpu_tex = self
                .dxgi
                .as_ref()
                .and_then(|d| d.last_gpu_tex.clone())
                .ok_or_else(|| CaptureError::Failed("Missing DXGI GPU texture".into()))?;
            let need_prime = !self.has_first_frame;
            let enc = self.h264.as_mut().unwrap();
            let mut pkt = None;
            let tries = if need_prime { 4 } else { 1 };
            for i in 0..tries {
                match enc.encode_d3d11_texture(&gpu_tex, ts_us + i * 16_666) {
                    Ok(Some(f)) => {
                        pkt = Some(f);
                        break;
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        warn!("GPU H.264 encode failed ({e}), retrying system-memory H.264 encoder");
                        let src_w = self.output.monitor.width.max(2) as u32;
                        let src_h = self.output.monitor.height.max(2) as u32;
                        let bitrate = default_lan_bitrate(self.stream_w, self.stream_h);
                        self.h264 = MfH264Encoder::new(
                            src_w,
                            src_h,
                            self.stream_w,
                            self.stream_h,
                            self.config.target_fps.clamp(15, 120) as u32,
                            bitrate,
                            None,
                        )
                        .ok();
                        break;
                    }
                }
            }
            if let Some(f) = pkt {
                return Ok(Some(DesktopFramePayload::H264 {
                    width: f.width,
                    height: f.height,
                    timestamp_us: f.timestamp_us,
                    is_keyframe: f.is_keyframe,
                    data: f.data,
                }));
            }
            if self.h264.is_some() {
                return Ok(None);
            }
        }

        // Tier 2 / Tier 3: Map DXGI staging once -> CPU H.264 MFT or sharp 4:4:4 WIC JPEG
        let dxgi = self
            .dxgi
            .as_mut()
            .ok_or_else(|| CaptureError::Failed("DXGI unavailable".into()))?;
        let need_prime = !self.has_first_frame;
        let stream_w = self.stream_w;
        let stream_h = self.stream_h;
        let h264 = &mut self.h264;
        let wic = &mut self.wic;
        let scaled_bgra = &mut self.scaled_bgra;
        let fallback_rgb = &mut self.fallback_rgb;

        dxgi.with_mapped_last_bgra(|bgra, src_w, src_h, stride| {
            encode_cpu_bgra_payload(
                bgra,
                src_w,
                src_h,
                stride,
                stream_w,
                stream_h,
                ts_us,
                need_prime,
                jpeg_quality,
                h264,
                wic,
                scaled_bgra,
                fallback_rgb,
            )
        })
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
            return self.maybe_emit_sharp_still();
        }

        let ts_us = self.started_at.elapsed().as_micros() as u64;
        let need_prime = !self.has_first_frame;
        let payload = encode_cpu_bgra_payload(
            bgra,
            w as usize,
            h as usize,
            (w as usize) * 4,
            self.stream_w,
            self.stream_h,
            ts_us,
            need_prime,
            jpeg_quality,
            &mut self.h264,
            &mut self.wic,
            &mut self.scaled_bgra,
            &mut self.fallback_rgb,
        )?;
        gdi.last_hash = Some(hash);
        self.last_source_was_dxgi = false;
        if let Some(frame) = payload {
            self.has_first_frame = true;
            self.last_motion_at = Some(Instant::now());
            self.still_sent = !matches!(frame, DesktopFramePayload::H264 { .. });
            self.pending_keyframe = false;
            return Ok(DesktopCaptureOutcome::Frame(frame));
        }
        Ok(DesktopCaptureOutcome::Unchanged)
    }

    /// After H.264 motion pauses for `STILL_SHARPEN_DELAY`, emit a single 4:4:4 high-quality
    /// still JPEG so colored text & UI edges look razor-sharp like a local monitor.
    fn maybe_emit_sharp_still(&mut self) -> Result<DesktopCaptureOutcome, CaptureError> {
        if !self.has_first_frame
            || self.still_sent
            || self.h264.is_none()
            || !self
                .last_motion_at
                .is_some_and(|t| t.elapsed() >= STILL_SHARPEN_DELAY)
        {
            return Ok(DesktopCaptureOutcome::Unchanged);
        }

        let stream_w = self.stream_w;
        let stream_h = self.stream_h;
        let wic = &mut self.wic;
        let scaled_bgra = &mut self.scaled_bgra;
        let fallback_rgb = &mut self.fallback_rgb;

        let encoded = if self.last_source_was_dxgi {
            if let Some(dxgi) = self.dxgi.as_mut() {
                dxgi.with_mapped_last_bgra(|bgra, src_w, src_h, stride| {
                    encode_bgra_jpeg_exact(
                        bgra,
                        src_w,
                        src_h,
                        stride,
                        stream_w,
                        stream_h,
                        STILL_SHARPEN_QUALITY,
                        true,
                        wic,
                        scaled_bgra,
                        fallback_rgb,
                    )
                })
                .ok()
            } else {
                None
            }
        } else if let Some(gdi) = self.gdi.as_ref() {
            encode_bgra_jpeg_exact(
                gdi.last_bgra(),
                gdi.width as usize,
                gdi.height as usize,
                (gdi.width as usize) * 4,
                stream_w,
                stream_h,
                STILL_SHARPEN_QUALITY,
                true,
                wic,
                scaled_bgra,
                fallback_rgb,
            )
            .ok()
        } else {
            None
        };

        self.still_sent = true;
        if let Some((width, height, data)) = encoded {
            return Ok(DesktopCaptureOutcome::Frame(DesktopFramePayload::Jpeg {
                width,
                height,
                data,
                is_still_refresh: true,
            }));
        }
        Ok(DesktopCaptureOutcome::Unchanged)
    }

    fn reencode_cached_keyframe(&mut self) -> Result<Option<DesktopFramePayload>, CaptureError> {
        if let Some(enc) = self.h264.as_mut() {
            enc.force_keyframe();
        }
        if self.last_source_was_dxgi && self.dxgi.as_ref().is_some_and(|d| d.last_gpu_tex.is_some())
        {
            return self.encode_current_dxgi(STILL_SHARPEN_QUALITY);
        }
        if let Some(gdi) = self.gdi.as_ref() {
            let ts_us = self.started_at.elapsed().as_micros() as u64;
            return encode_cpu_bgra_payload(
                gdi.last_bgra(),
                gdi.width as usize,
                gdi.height as usize,
                (gdi.width as usize) * 4,
                self.stream_w,
                self.stream_h,
                ts_us,
                true,
                STILL_SHARPEN_QUALITY,
                &mut self.h264,
                &mut self.wic,
                &mut self.scaled_bgra,
                &mut self.fallback_rgb,
            );
        }
        Ok(None)
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_cpu_bgra_payload(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    stride: usize,
    stream_w: u32,
    stream_h: u32,
    ts_us: u64,
    need_prime: bool,
    jpeg_quality: u8,
    h264: &mut Option<MfH264Encoder>,
    wic: &mut Option<WicJpegEncoder>,
    scaled_bgra: &mut Vec<u8>,
    fallback_rgb: &mut Vec<u8>,
) -> Result<Option<DesktopFramePayload>, CaptureError> {
    if let Some(enc) = h264.as_mut() {
        let tries = if need_prime { 4 } else { 1 };
        for i in 0..tries {
            match enc.encode_bgra(bgra, src_w, src_h, stride, ts_us + i * 16_666) {
                Ok(Some(f)) => {
                    return Ok(Some(DesktopFramePayload::H264 {
                        width: f.width,
                        height: f.height,
                        timestamp_us: f.timestamp_us,
                        is_keyframe: f.is_keyframe,
                        data: f.data,
                    }));
                }
                Ok(None) => continue,
                Err(e) => {
                    warn!("CPU H.264 encode failed ({e}), falling back to sharp 4:4:4 JPEG");
                    *h264 = None;
                    break;
                }
            }
        }
        if h264.is_some() {
            return Ok(None);
        }
    }

    let (width, height, data) = encode_bgra_jpeg_exact(
        bgra,
        src_w,
        src_h,
        stride,
        stream_w,
        stream_h,
        jpeg_quality,
        true, // Always use 4:4:4 subsampling in desktop mode for crisp text.
        wic,
        scaled_bgra,
        fallback_rgb,
    )?;
    Ok(Some(DesktopFramePayload::Jpeg {
        width,
        height,
        data,
        is_still_refresh: false,
    }))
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
    fn wic_encodes_strided_bgra_with_exact_colors_and_zero_stripes() {
        let mut wic = WicJpegEncoder::new().expect("WIC encoder init");
        // Non-16-aligned width with padded DXGI-like RowPitch (stride > width * 4)
        let w = 1366u32;
        let h = 768u32;
        let stride = 5632u32;
        let mut bgra = vec![0u8; (stride as usize) * (h as usize)];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let p = y * (stride as usize) + x * 4;
                // 4 distinct solid quadrants + crisp vertical divider line at x == 683
                let (r, g, b) = if x == 683 {
                    (255u8, 255u8, 0u8)
                } else {
                    match (x < 683, y < 384) {
                        (true, true) => (220u8, 25u8, 30u8),
                        (false, true) => (30u8, 210u8, 40u8),
                        (true, false) => (25u8, 45u8, 225u8),
                        (false, false) => (240u8, 240u8, 240u8),
                    }
                };
                bgra[p] = b;
                bgra[p + 1] = g;
                bgra[p + 2] = r;
                bgra[p + 3] = 255;
            }
        }

        for sub444 in [true, false] {
            let jpeg = wic
                .encode_bgra(&bgra, w, h, stride, 90, sub444)
                .expect("WIC encode");
            let img = image::load_from_memory(&jpeg)
                .expect("decode WIC JPEG")
                .to_rgb8();
            assert_eq!(img.dimensions(), (w, h));

            // Verify actual decoded RGB pixels in every quadrant — catches any 24bpp/32bpp stripe bug!
            let checks = [
                ("TL Red", 200u32, 150u32, [220u8, 25u8, 30u8]),
                ("TR Green", 1050u32, 150u32, [30u8, 210u8, 40u8]),
                ("BL Blue", 200u32, 580u32, [25u8, 45u8, 225u8]),
                ("BR White", 1050u32, 580u32, [240u8, 240u8, 240u8]),
            ];
            for (name, x, y, exp) in checks {
                // Sample a 16-pixel horizontal span to make sure there are NO periodic stripes!
                for dx in 0..16 {
                    let px = img.get_pixel(x + dx, y).0;
                    assert!(
                        px[0].abs_diff(exp[0]) <= 8
                            && px[1].abs_diff(exp[1]) <= 8
                            && px[2].abs_diff(exp[2]) <= 8,
                        "sub444={sub444} {name} pixel ({},{}) mismatch: got {:?}, expected {:?}",
                        x + dx,
                        y,
                        px,
                        exp
                    );
                }
            }
        }

        // Also test downscale path + pixel accuracy
        let mut scaled = Vec::new();
        let (dw, dh) =
            downscale_bgra_strided_to_bgra(&bgra, w as usize, h as usize, stride as usize, 640, &mut scaled);
        assert_eq!((dw, dh), (640, 360));
        let jpeg_small = wic
            .encode_bgra(&scaled, dw, dh, dw * 4, 88, true)
            .expect("WIC scaled encode");
        let small = image::load_from_memory(&jpeg_small)
            .expect("decode scaled JPEG")
            .to_rgb8();
        assert_eq!(small.dimensions(), (640, 360));
        let tl = small.get_pixel(100, 80).0;
        assert!(tl[0] > 205 && tl[1] < 40 && tl[2] < 45, "Scaled TL Red mismatch: {tl:?}");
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
