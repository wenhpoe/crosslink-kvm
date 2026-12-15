use crate::CaptureError;
use std::mem::ManuallyDrop;
use std::ptr::null_mut;
use tracing::{debug, info};
use windows::core::{Interface, BOOL};
use windows::Win32::Foundation::{E_FAIL, S_FALSE, S_OK};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_UnconstrainedVBR,
    eAVEncH264VProfile_Base, eAVEncH264VProfile_High, eAVEncH264VProfile_Main, ICodecAPI, IMFActivate,
    IMFDXGIDeviceManager, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform, METransformHaveOutput, METransformNeedInput, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFSampleExtension_CleanPoint, MFShutdown, MFStartup, MFTEnumEx,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQuality,
    CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncH264CABACEnable, CODECAPI_AVEncMPVDefaultBPictureCount,
    CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVEncVideoMaxQP,
    CODECAPI_AVEncVideoMinQP, CODECAPI_AVLowLatencyMode,
    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MFSTARTUP_NOSOCKET, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_E_NO_EVENTS_AVAILABLE,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT,
    MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;

const MF_VIDEO_PRIMARIES_BT709: u32 = 2;
const MF_VIDEO_TRANSFER_MATRIX_BT709: u32 = 1;
const MF_NOMINAL_RANGE_16_235: u32 = 2;

/// Encoded H.264 Annex-B access unit ready for streaming and WebCodecs decoding.
#[derive(Debug, Clone)]
pub(crate) struct EncodedH264Frame {
    pub width: u32,
    pub height: u32,
    pub timestamp_us: u64,
    pub is_keyframe: bool,
    pub data: Vec<u8>,
}

/// Compute even H.264 stream dimensions respecting native resolution whenever the source fits
/// inside the viewer's physical pixel budget (up to 4K 3840x2160).
pub(crate) fn compute_stream_dims(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let cap_w = max_w.clamp(320, 3840);
    let cap_h = max_h.clamp(240, 2160);
    let (w, h) = if src_w <= cap_w && src_h <= cap_h {
        (src_w, src_h)
    } else {
        let sx = cap_w as f64 / src_w.max(1) as f64;
        let sy = cap_h as f64 / src_h.max(1) as f64;
        let scale = sx.min(sy);
        (
            (src_w as f64 * scale).round() as u32,
            (src_h as f64 * scale).round() as u32,
        )
    };
    let even_w = (w & !1).max(2);
    let even_h = (h & !1).max(2);
    (even_w, even_h)
}

/// Choose an ultra-sharp LAN-native bitrate based on stream pixel count so motion stays crisp.
pub(crate) fn default_lan_bitrate(width: u32, height: u32) -> u32 {
    let pixels = (width as u64) * (height as u64);
    if pixels >= 3840 * 2000 {
        80_000_000
    } else if pixels >= 2560 * 1400 {
        60_000_000
    } else if pixels >= 1920 * 1000 {
        45_000_000
    } else {
        28_000_000
    }
}

fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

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

struct MfGuard;

impl MfGuard {
    fn init() -> Result<Self, CaptureError> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
                .map_err(|e| CaptureError::Failed(format!("MFStartup failed: {e}")))?;
        }
        Ok(Self)
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

// =========================================================================
// Annex-B NAL Parser & SPS/PPS Guardian (guarantees clean WebCodecs decode)
// =========================================================================

struct NalSpan {
    start: usize, // start of start code (00 00 01 or 00 00 00 01)
    #[cfg(test)]
    nal_start: usize, // first byte of NAL header
    end: usize,   // exclusive end
    nal_type: u8,
}

fn find_annexb_nals(data: &[u8]) -> Vec<NalSpan> {
    let mut starts: Vec<(usize, usize)> = Vec::with_capacity(8);
    let len = data.len();
    let mut i = 0usize;
    while i + 3 <= len {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            }
            if i + 4 <= len && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }

    let mut out = Vec::with_capacity(starts.len());
    for (idx, &(sc_start, nal_start)) in starts.iter().enumerate() {
        let end = starts
            .get(idx + 1)
            .map(|&(next_sc, _)| next_sc)
            .unwrap_or(len);
        if nal_start < end {
            let nal_type = data[nal_start] & 0x1F;
            out.push(NalSpan {
                start: sc_start,
                #[cfg(test)]
                nal_start,
                end,
                nal_type,
            });
        }
    }
    out
}

/// Extract WebCodecs `avc1.PPCCLL` codec string from an Annex-B bitstream containing an SPS NAL.
#[cfg(test)]
pub(crate) fn parse_avc_codec_string(annexb: &[u8]) -> Option<String> {
    for nal in find_annexb_nals(annexb) {
        if nal.nal_type == 7 && nal.nal_start + 4 <= nal.end {
            let p = annexb[nal.nal_start + 1];
            let c = annexb[nal.nal_start + 2];
            let l = annexb[nal.nal_start + 3];
            return Some(format!("avc1.{p:02x}{c:02x}{l:02x}"));
        }
    }
    None
}

/// Fast BT.709 Studio-range BGRA (strided, optional scale) -> packed NV12 conversion.
/// Uses exact integer coefficients matching H.264 BT.709 (Y: 16..235, UV: 16..240)
/// with 2x2 chroma averaging for clean colored text edges.
pub(crate) fn bgra_strided_to_nv12(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    src_stride: usize,
    dst_w: usize,
    dst_h: usize,
    nv12_out: &mut Vec<u8>,
) {
    let dst_w = dst_w & !1;
    let dst_h = dst_h & !1;
    let y_size = dst_w * dst_h;
    let uv_size = y_size / 2;
    nv12_out.resize(y_size + uv_size, 0);
    let (y_plane, uv_plane) = nv12_out.split_at_mut(y_size);
    let stride = src_stride.max(src_w * 4);

    if src_w == dst_w && src_h == dst_h {
        let row_bytes = dst_w * 4;
        // Process 2 rows at a time to compute 2x2 averaged UV without re-reading BGRA twice.
        for by in (0..dst_h).step_by(2) {
            let r0_off = by * stride;
            let r1_off = (by + 1) * stride;
            let Some(row0) = bgra.get(r0_off..r0_off + row_bytes) else {
                break;
            };
            let Some(row1) = bgra.get(r1_off..r1_off + row_bytes) else {
                break;
            };
            let (y_row0, y_row1) = y_plane[by * dst_w..(by + 2) * dst_w].split_at_mut(dst_w);
            let uv_row = &mut uv_plane[(by / 2) * dst_w..(by / 2 + 1) * dst_w];

            for bx in (0..dst_w).step_by(2) {
                let p0 = bx * 4;
                let p1 = p0 + 4;

                let b00 = row0[p0] as i32;
                let g00 = row0[p0 + 1] as i32;
                let r00 = row0[p0 + 2] as i32;

                let b01 = row0[p1] as i32;
                let g01 = row0[p1 + 1] as i32;
                let r01 = row0[p1 + 2] as i32;

                let b10 = row1[p0] as i32;
                let g10 = row1[p0 + 1] as i32;
                let r10 = row1[p0 + 2] as i32;

                let b11 = row1[p1] as i32;
                let g11 = row1[p1 + 1] as i32;
                let r11 = row1[p1 + 2] as i32;

                // BT.709 Studio range: Y = 16 + (47*R + 157*G + 16*B + 128) >> 8
                y_row0[bx] = (16 + ((47 * r00 + 157 * g00 + 16 * b00 + 128) >> 8)).clamp(16, 235) as u8;
                y_row0[bx + 1] = (16 + ((47 * r01 + 157 * g01 + 16 * b01 + 128) >> 8)).clamp(16, 235) as u8;
                y_row1[bx] = (16 + ((47 * r10 + 157 * g10 + 16 * b10 + 128) >> 8)).clamp(16, 235) as u8;
                y_row1[bx + 1] = (16 + ((47 * r11 + 157 * g11 + 16 * b11 + 128) >> 8)).clamp(16, 235) as u8;

                // 2x2 average RGB for chroma
                let r = (r00 + r01 + r10 + r11 + 2) >> 2;
                let g = (g00 + g01 + g10 + g11 + 2) >> 2;
                let b = (b00 + b01 + b10 + b11 + 2) >> 2;

                // BT.709 Studio range:
                // U = 128 + (-26*R - 87*G + 112*B + 128) >> 8
                // V = 128 + (112*R - 102*G - 10*B + 128) >> 8
                uv_row[bx] = (128 + ((-26 * r - 87 * g + 112 * b + 128) >> 8)).clamp(16, 240) as u8;
                uv_row[bx + 1] = (128 + ((112 * r - 102 * g - 10 * b + 128) >> 8)).clamp(16, 240) as u8;
            }
        }
        return;
    }

    // Scaled path: fixed-point sampling + BT.709 studio conversion.
    let x_step = (((src_w as u64) << 16) / (dst_w as u64)).max(1);
    let y_step = (((src_h as u64) << 16) / (dst_h as u64)).max(1);
    for by in (0..dst_h).step_by(2) {
        let sy0 = (((by as u64 * y_step) >> 16) as usize).min(src_h - 1);
        let sy1 = ((((by + 1) as u64 * y_step) >> 16) as usize).min(src_h - 1);
        let Some(row0) = bgra.get(sy0 * stride..sy0 * stride + src_w * 4) else {
            break;
        };
        let Some(row1) = bgra.get(sy1 * stride..sy1 * stride + src_w * 4) else {
            break;
        };
        let (y_row0, y_row1) = y_plane[by * dst_w..(by + 2) * dst_w].split_at_mut(dst_w);
        let uv_row = &mut uv_plane[(by / 2) * dst_w..(by / 2 + 1) * dst_w];

        let mut sx_fp: u64 = 0;
        for bx in (0..dst_w).step_by(2) {
            let sx0 = ((sx_fp >> 16) as usize).min(src_w - 1);
            sx_fp += x_step;
            let sx1 = ((sx_fp >> 16) as usize).min(src_w - 1);
            sx_fp += x_step;

            let p0 = sx0 * 4;
            let p1 = sx1 * 4;

            let b00 = row0[p0] as i32;
            let g00 = row0[p0 + 1] as i32;
            let r00 = row0[p0 + 2] as i32;

            let b01 = row0[p1] as i32;
            let g01 = row0[p1 + 1] as i32;
            let r01 = row0[p1 + 2] as i32;

            let b10 = row1[p0] as i32;
            let g10 = row1[p0 + 1] as i32;
            let r10 = row1[p0 + 2] as i32;

            let b11 = row1[p1] as i32;
            let g11 = row1[p1 + 1] as i32;
            let r11 = row1[p1 + 2] as i32;

            y_row0[bx] = (16 + ((47 * r00 + 157 * g00 + 16 * b00 + 128) >> 8)).clamp(16, 235) as u8;
            y_row0[bx + 1] = (16 + ((47 * r01 + 157 * g01 + 16 * b01 + 128) >> 8)).clamp(16, 235) as u8;
            y_row1[bx] = (16 + ((47 * r10 + 157 * g10 + 16 * b10 + 128) >> 8)).clamp(16, 235) as u8;
            y_row1[bx + 1] = (16 + ((47 * r11 + 157 * g11 + 16 * b11 + 128) >> 8)).clamp(16, 235) as u8;

            let r = (r00 + r01 + r10 + r11 + 2) >> 2;
            let g = (g00 + g01 + g10 + g11 + 2) >> 2;
            let b = (b00 + b01 + b10 + b11 + 2) >> 2;

            uv_row[bx] = (128 + ((-26 * r - 87 * g + 112 * b + 128) >> 8)).clamp(16, 240) as u8;
            uv_row[bx + 1] = (128 + ((112 * r - 102 * g - 10 * b + 128) >> 8)).clamp(16, 240) as u8;
        }
    }
}

// =========================================================================
// GPU D3D11 VideoProcessor (BGRA Texture -> NV12 Texture, zero CPU copy)
// =========================================================================

struct GpuBgraToNv12 {
    _device: ID3D11Device,
    context: ID3D11DeviceContext,
    _video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    _enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input_tex: ID3D11Texture2D,
    input_view: ID3D11VideoProcessorInputView,
    nv12_tex: ID3D11Texture2D,
    output_view: ID3D11VideoProcessorOutputView,
}

impl GpuBgraToNv12 {
    fn new(
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> windows::core::Result<Self> {
        unsafe {
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            let video_device: ID3D11VideoDevice = device.cast()?;
            let video_context: ID3D11VideoContext = context.cast()?;

            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                InputWidth: src_w,
                InputHeight: src_h,
                OutputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                OutputWidth: dst_w,
                OutputHeight: dst_h,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let enumerator = video_device.CreateVideoProcessorEnumerator(&content_desc)?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;

            // Input color space: Full-range RGB (0..255), BT.709.
            // D3D11_VIDEO_PROCESSOR_COLOR_SPACE bitfield:
            // bit 0: Usage (0=Playback), bit 1: RGB_Range (0=Full), bit 2: YCbCr_Matrix (1=BT.709),
            // bit 3: YCbCr_xvYCC (0), bits 4..5: Nominal_Range (2=0_255 for RGB, 1=16_235 for NV12).
            let in_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: (1 << 2) | (2 << 4),
            };
            let out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: (1 << 2) | (1 << 4),
            };
            video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &in_cs);
            video_context.VideoProcessorSetOutputColorSpace(&processor, &out_cs);

            let input_desc = D3D11_TEXTURE2D_DESC {
                Width: src_w,
                Height: src_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut input_tex = None;
            device.CreateTexture2D(&input_desc, None, Some(&mut input_tex))?;
            let input_tex = input_tex.ok_or_else(|| windows::core::Error::from(E_FAIL))?;

            let iv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut input_view = None;
            video_device.CreateVideoProcessorInputView(
                &input_tex,
                &enumerator,
                &iv_desc,
                Some(&mut input_view),
            )?;
            let input_view = input_view.ok_or_else(|| windows::core::Error::from(E_FAIL))?;

            let nv12_desc = D3D11_TEXTURE2D_DESC {
                Width: dst_w,
                Height: dst_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut nv12_tex = None;
            device.CreateTexture2D(&nv12_desc, None, Some(&mut nv12_tex))?;
            let nv12_tex = nv12_tex.ok_or_else(|| windows::core::Error::from(E_FAIL))?;

            let ov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut output_view = None;
            video_device.CreateVideoProcessorOutputView(
                &nv12_tex,
                &enumerator,
                &ov_desc,
                Some(&mut output_view),
            )?;
            let output_view = output_view.ok_or_else(|| windows::core::Error::from(E_FAIL))?;

            Ok(Self {
                _device: device,
                context,
                _video_device: video_device,
                video_context,
                _enumerator: enumerator,
                processor,
                input_tex,
                input_view,
                nv12_tex,
                output_view,
            })
        }
    }

    fn convert_texture(&self, src_bgra_tex: &ID3D11Texture2D) -> windows::core::Result<ID3D11Texture2D> {
        unsafe {
            self.context.CopyResource(&self.input_tex, src_bgra_tex);
            self.run_video_processor_blt()
        }
    }

    fn convert_cpu_bgra(&self, bgra: &[u8], src_stride: u32) -> windows::core::Result<ID3D11Texture2D> {
        unsafe {
            self.context.UpdateSubresource(
                &self.input_tex,
                0,
                None,
                bgra.as_ptr() as *const _,
                src_stride,
                0,
            );
            self.run_video_processor_blt()
        }
    }

    unsafe fn run_video_processor_blt(&self) -> windows::core::Result<ID3D11Texture2D> {
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: BOOL(1),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: null_mut(),
            pInputSurface: ManuallyDrop::new(Some(self.input_view.clone())),
            ppFutureSurfaces: null_mut(),
            ppPastSurfacesRight: null_mut(),
            pInputSurfaceRight: ManuallyDrop::new(None),
            ppFutureSurfacesRight: null_mut(),
        };
        let res = self.video_context.VideoProcessorBlt(
            &self.processor,
            &self.output_view,
            0,
            std::slice::from_ref(&stream),
        );
        ManuallyDrop::drop(&mut stream.pInputSurface);
        ManuallyDrop::drop(&mut stream.pInputSurfaceRight);
        res?;
        self.context.Flush();
        Ok(self.nv12_tex.clone())
    }
}

// =========================================================================
// Windows Media Foundation H.264 Low-Latency Encoder (Hardware + Software)
// =========================================================================

pub(crate) struct MfH264Encoder {
    transform: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    dxgi_mgr: Option<IMFDXGIDeviceManager>,
    gpu_conv: Option<GpuBgraToNv12>,
    #[cfg(test)]
    is_hardware: bool,
    is_async: bool,
    provides_samples: bool,
    input_stream_id: u32,
    output_stream_id: u32,
    output_buf_min_size: u32,
    pending_need_input: usize,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    frame_index: u64,
    force_next_keyframe: bool,
    cached_sps: Vec<u8>,
    cached_pps: Vec<u8>,
    nv12_scratch: Vec<u8>,
    // Drop order is CRITICAL: COM/MF objects above MUST drop BEFORE `_mf` and `_com`.
    _mf: MfGuard,
    _com: ComGuard,
}

impl MfH264Encoder {
    /// Create a low-latency H.264 encoder for `(width, height)` (must be even).
    /// When `dxgi_device` is provided and matches a hardware MFT, binds `IMFDXGIDeviceManager`
    /// and a D3D11 VideoProcessor for zero-CPU-copy GPU encoding.
    pub(crate) fn new(
        src_w: u32,
        src_h: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        dxgi_device: Option<(ID3D11Device, ID3D11DeviceContext)>,
    ) -> Result<Self, CaptureError> {
        let com = ComGuard::init();
        let mf = MfGuard::init()?;

        let width = (width & !1).max(2);
        let height = (height & !1).max(2);
        let fps = fps.clamp(15, 120);

        // 1. Try hardware MFT with D3D11 GPU zero-copy first (NVENC / Intel QSV / AMD AMF).
        if dxgi_device.is_some() {
            if let Ok(enc) = Self::try_init_category(
                src_w,
                src_h,
                width,
                height,
                fps,
                bitrate,
                dxgi_device.clone(),
                true,
            ) {
                info!(
                    "Media Foundation HARDWARE H.264 encoder ready ({}x{} @ {}fps, {:.1} Mbps, gpu_conv={})",
                    width,
                    height,
                    fps,
                    bitrate as f64 / 1_000_000.0,
                    enc.gpu_conv.is_some()
                );
                return Ok(enc.with_guards(mf, com));
            }
        }

        // 2. Try hardware MFT with system-memory NV12 (covers multi-GPU laptops & virtual displays).
        if let Ok(enc) = Self::try_init_category(
            src_w,
            src_h,
            width,
            height,
            fps,
            bitrate,
            None,
            true,
        ) {
            info!(
                "Media Foundation HARDWARE H.264 encoder ready ({}x{} @ {}fps, {:.1} Mbps, gpu_conv=false)",
                width,
                height,
                fps,
                bitrate as f64 / 1_000_000.0
            );
            return Ok(enc.with_guards(mf, com));
        }

        // 3. Fallback to built-in Windows software H.264 MFT (CMSH264EncoderMFT).
        let enc = Self::try_init_category(
            src_w,
            src_h,
            width,
            height,
            fps,
            bitrate,
            None,
            false,
        )?;
        info!(
            "Media Foundation SOFTWARE H.264 encoder ready ({}x{} @ {}fps, {:.1} Mbps)",
            width,
            height,
            fps,
            bitrate as f64 / 1_000_000.0
        );
        Ok(enc.with_guards(mf, com))
    }

    #[cfg(test)]
    pub(crate) fn is_hardware(&self) -> bool {
        self.is_hardware
    }

    pub(crate) fn uses_gpu_input(&self) -> bool {
        self.gpu_conv.is_some() && self.dxgi_mgr.is_some()
    }

    pub(crate) fn force_keyframe(&mut self) {
        self.force_next_keyframe = true;
    }

    pub(crate) fn set_bitrate(&mut self, bitrate: u32) {
        let clamped = bitrate.clamp(10_000_000, 100_000_000);
        if clamped.abs_diff(self.bitrate) < 2_000_000 {
            return;
        }
        self.bitrate = clamped;
        if let Some(api) = self.codec_api.as_ref() {
            unsafe {
                let v = VARIANT::from(clamped);
                let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &v);
                let max_v = VARIANT::from((clamped as u64 * 3 / 2).min(120_000_000) as u32);
                let _ = api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &max_v);
            }
        }
    }

    /// Encode directly from a DXGI D3D11 BGRA texture (GPU -> GPU NV12 -> GPU H.264, zero CPU copy).
    pub(crate) fn encode_d3d11_texture(
        &mut self,
        src_bgra_tex: &ID3D11Texture2D,
        timestamp_us: u64,
    ) -> Result<Option<EncodedH264Frame>, CaptureError> {
        let Some(conv) = self.gpu_conv.as_ref() else {
            return Err(CaptureError::Failed("GPU NV12 converter unavailable".into()));
        };
        let nv12_tex = conv
            .convert_texture(src_bgra_tex)
            .map_err(|e| CaptureError::Failed(format!("D3D11 VideoProcessorBlt failed: {e}")))?;

        let sample = unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &nv12_tex, 0, false)
                .map_err(|e| CaptureError::Failed(format!("MFCreateDXGISurfaceBuffer failed: {e}")))?;
            let sample = MFCreateSample()
                .map_err(|e| CaptureError::Failed(format!("MFCreateSample failed: {e}")))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| CaptureError::Failed(format!("AddBuffer failed: {e}")))?;
            sample
        };
        self.encode_sample(sample, timestamp_us)
    }

    /// Encode from CPU strided BGRA pixels (used on GDI initial frame or non-D3D11 MFT).
    /// When this encoder is bound to a D3D11 device manager, uploads BGRA directly via
    /// `UpdateSubresource` -> D3D11 VideoProcessor -> GPU NV12 so hardware MFTs never reject
    /// mismatched CPU memory buffers.
    pub(crate) fn encode_bgra(
        &mut self,
        bgra: &[u8],
        src_w: usize,
        src_h: usize,
        src_stride: usize,
        timestamp_us: u64,
    ) -> Result<Option<EncodedH264Frame>, CaptureError> {
        if self.uses_gpu_input() {
            if let Some(conv) = self.gpu_conv.as_ref() {
                if let Ok(nv12_tex) = conv.convert_cpu_bgra(bgra, src_stride as u32) {
                    let sample = unsafe {
                        let buffer =
                            MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &nv12_tex, 0, false)
                                .map_err(|e| {
                                    CaptureError::Failed(format!(
                                        "MFCreateDXGISurfaceBuffer(cpu->gpu) failed: {e}"
                                    ))
                                })?;
                        let sample = MFCreateSample()
                            .map_err(|e| CaptureError::Failed(format!("MFCreateSample failed: {e}")))?;
                        sample
                            .AddBuffer(&buffer)
                            .map_err(|e| CaptureError::Failed(format!("AddBuffer failed: {e}")))?;
                        sample
                    };
                    return self.encode_sample(sample, timestamp_us);
                }
            }
        }
        bgra_strided_to_nv12(
            bgra,
            src_w,
            src_h,
            src_stride,
            self.width as usize,
            self.height as usize,
            &mut self.nv12_scratch,
        );
        let len = self.nv12_scratch.len() as u32;
        let sample = unsafe {
            let buffer = MFCreateMemoryBuffer(len)
                .map_err(|e| CaptureError::Failed(format!("MFCreateMemoryBuffer failed: {e}")))?;
            let mut ptr = null_mut();
            buffer
                .Lock(&mut ptr, None, None)
                .map_err(|e| CaptureError::Failed(format!("MFBuffer Lock failed: {e}")))?;
            std::ptr::copy_nonoverlapping(self.nv12_scratch.as_ptr(), ptr, self.nv12_scratch.len());
            let _ = buffer.Unlock();
            buffer
                .SetCurrentLength(len)
                .map_err(|e| CaptureError::Failed(format!("SetCurrentLength failed: {e}")))?;
            let sample = MFCreateSample()
                .map_err(|e| CaptureError::Failed(format!("MFCreateSample failed: {e}")))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| CaptureError::Failed(format!("AddBuffer failed: {e}")))?;
            sample
        };
        self.encode_sample(sample, timestamp_us)
    }

    fn encode_sample(
        &mut self,
        sample: IMFSample,
        timestamp_us: u64,
    ) -> Result<Option<EncodedH264Frame>, CaptureError> {
        let hns_duration = (10_000_000i64 / (self.fps as i64)).max(1);
        let hns_time = (self.frame_index as i64) * hns_duration;
        self.frame_index = self.frame_index.wrapping_add(1);

        unsafe {
            let _ = sample.SetSampleTime(hns_time);
            let _ = sample.SetSampleDuration(hns_duration);
        }

        if self.force_next_keyframe {
            if let Some(api) = self.codec_api.as_ref() {
                unsafe {
                    let v = VARIANT::from(1u32);
                    let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &v);
                }
            }
            self.force_next_keyframe = false;
        }

        if self.is_async {
            self.encode_sample_async(sample, timestamp_us)
        } else {
            self.encode_sample_sync(sample, timestamp_us)
        }
    }

    fn encode_sample_sync(
        &mut self,
        sample: IMFSample,
        timestamp_us: u64,
    ) -> Result<Option<EncodedH264Frame>, CaptureError> {
        unsafe {
            self.transform
                .ProcessInput(self.input_stream_id, &sample, 0)
                .map_err(|e| CaptureError::Failed(format!("Sync MFT ProcessInput failed: {e}")))?;
        }
        let mut latest: Option<EncodedH264Frame> = None;
        for _ in 0..8 {
            match self.pull_output_sample(timestamp_us)? {
                PullOutput::Frame(f) => latest = Some(f),
                PullOutput::NeedMoreInput => break,
                PullOutput::StreamChange => {
                    self.refresh_output_stream_info()?;
                }
            }
        }
        Ok(latest)
    }

    fn encode_sample_async(
        &mut self,
        sample: IMFSample,
        timestamp_us: u64,
    ) -> Result<Option<EncodedH264Frame>, CaptureError> {
        let event_gen = self
            .event_gen
            .clone()
            .ok_or_else(|| CaptureError::Failed("Async MFT missing IMFMediaEventGenerator".into()))?;

        let mut latest: Option<EncodedH264Frame> = None;

        // Drain queued events non-blocking first.
        while let Some(ev_type) = next_event_nonblocking(&event_gen)? {
            if ev_type == METransformNeedInput.0 as u32 {
                self.pending_need_input += 1;
            } else if ev_type == METransformHaveOutput.0 as u32 {
                if let PullOutput::Frame(f) = self.pull_output_sample(timestamp_us)? {
                    latest = Some(f);
                }
            }
        }

        // Wait until the MFT asks for input (in low-latency mode this is immediate).
        let mut guard_iters = 0usize;
        while self.pending_need_input == 0 {
            guard_iters += 1;
            if guard_iters > 32 {
                return Err(CaptureError::Failed("Async MFT stalled waiting for NeedInput".into()));
            }
            let ev = unsafe {
                event_gen
                    .GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                    .map_err(|e| CaptureError::Failed(format!("Async MFT GetEvent failed: {e}")))?
            };
            let ev_type = unsafe {
                ev.GetType()
                    .map_err(|e| CaptureError::Failed(format!("IMFMediaEvent::GetType failed: {e}")))?
            };
            if ev_type == METransformNeedInput.0 as u32 {
                self.pending_need_input += 1;
            } else if ev_type == METransformHaveOutput.0 as u32 {
                if let PullOutput::Frame(f) = self.pull_output_sample(timestamp_us)? {
                    latest = Some(f);
                }
            }
        }

        unsafe {
            self.transform
                .ProcessInput(self.input_stream_id, &sample, 0)
                .map_err(|e| CaptureError::Failed(format!("Async MFT ProcessInput failed: {e}")))?;
        }
        self.pending_need_input = self.pending_need_input.saturating_sub(1);

        // Wait for output; if the MFT asks for another input before emitting (1-frame priming),
        // record pending_need_input and return immediately without deadlocking.
        for _ in 0..16 {
            let ev = unsafe {
                event_gen
                    .GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                    .map_err(|e| CaptureError::Failed(format!("Async MFT GetEvent(out) failed: {e}")))?
            };
            let ev_type = unsafe {
                ev.GetType()
                    .map_err(|e| CaptureError::Failed(format!("IMFMediaEvent::GetType failed: {e}")))?
            };
            if ev_type == METransformHaveOutput.0 as u32 {
                match self.pull_output_sample(timestamp_us)? {
                    PullOutput::Frame(f) => {
                        latest = Some(f);
                        break;
                    }
                    PullOutput::StreamChange => {
                        self.refresh_output_stream_info()?;
                    }
                    PullOutput::NeedMoreInput => break,
                }
            } else if ev_type == METransformNeedInput.0 as u32 {
                self.pending_need_input += 1;
                if latest.is_some() || self.frame_index <= 4 {
                    break;
                }
            }
        }

        Ok(latest)
    }

    fn pull_output_sample(&mut self, timestamp_us: u64) -> Result<PullOutput, CaptureError> {
        unsafe {
            let pre_sample = if self.provides_samples {
                None
            } else {
                let sample = MFCreateSample()
                    .map_err(|e| CaptureError::Failed(format!("Output MFCreateSample failed: {e}")))?;
                let buf = MFCreateMemoryBuffer(self.output_buf_min_size.max(512 * 1024))
                    .map_err(|e| CaptureError::Failed(format!("Output MFCreateMemoryBuffer failed: {e}")))?;
                sample
                    .AddBuffer(&buf)
                    .map_err(|e| CaptureError::Failed(format!("Output AddBuffer failed: {e}")))?;
                Some(sample)
            };

            let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.output_stream_id,
                pSample: ManuallyDrop::new(pre_sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            };
            let mut status = 0u32;
            let res = self
                .transform
                .ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status);

            let out_sample = ManuallyDrop::into_inner(out_buf.pSample);
            let _out_events = ManuallyDrop::into_inner(out_buf.pEvents);

            match res {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    return Ok(PullOutput::NeedMoreInput);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    return Ok(PullOutput::StreamChange);
                }
                Err(e) => {
                    return Err(CaptureError::Failed(format!("MFT ProcessOutput failed: {e}")));
                }
            }

            let Some(sample) = out_sample else {
                return Ok(PullOutput::NeedMoreInput);
            };
            let clean_point = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let contig = sample
                .ConvertToContiguousBuffer()
                .map_err(|e| CaptureError::Failed(format!("ConvertToContiguousBuffer failed: {e}")))?;
            let mut ptr = null_mut();
            let mut cur_len = 0u32;
            contig
                .Lock(&mut ptr, None, Some(&mut cur_len))
                .map_err(|e| CaptureError::Failed(format!("Output buffer Lock failed: {e}")))?;
            let raw = if !ptr.is_null() && cur_len > 0 {
                std::slice::from_raw_parts(ptr, cur_len as usize).to_vec()
            } else {
                Vec::new()
            };
            let _ = contig.Unlock();

            if raw.is_empty() {
                return Ok(PullOutput::NeedMoreInput);
            }

            let (data, is_keyframe) = self.normalize_annexb_packet(raw, clean_point);
            Ok(PullOutput::Frame(EncodedH264Frame {
                width: self.width,
                height: self.height,
                timestamp_us,
                is_keyframe,
                data,
            }))
        }
    }

    fn normalize_annexb_packet(&mut self, raw: Vec<u8>, clean_point: bool) -> (Vec<u8>, bool) {
        let nals = find_annexb_nals(&raw);
        let mut has_sps = false;
        let mut has_pps = false;
        let mut has_idr = false;

        for nal in &nals {
            match nal.nal_type {
                7 => {
                    has_sps = true;
                    self.cached_sps.clear();
                    self.cached_sps.extend_from_slice(&raw[nal.start..nal.end]);
                }
                8 => {
                    has_pps = true;
                    self.cached_pps.clear();
                    self.cached_pps.extend_from_slice(&raw[nal.start..nal.end]);
                }
                5 => {
                    has_idr = true;
                }
                _ => {}
            }
        }

        let is_keyframe = has_idr || clean_point;
        if is_keyframe && (!has_sps || !has_pps) && !self.cached_sps.is_empty() && !self.cached_pps.is_empty() {
            let mut combined =
                Vec::with_capacity(self.cached_sps.len() + self.cached_pps.len() + raw.len());
            if !has_sps {
                combined.extend_from_slice(&self.cached_sps);
            }
            if !has_pps {
                combined.extend_from_slice(&self.cached_pps);
            }
            combined.extend_from_slice(&raw);
            return (combined, true);
        }
        (raw, is_keyframe)
    }

    fn refresh_output_stream_info(&mut self) -> Result<(), CaptureError> {
        unsafe {
            let info = self
                .transform
                .GetOutputStreamInfo(self.output_stream_id)
                .map_err(|e| CaptureError::Failed(format!("GetOutputStreamInfo failed: {e}")))?;
            let flags = info.dwFlags;
            self.provides_samples = (flags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0
                || (flags & (MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)) != 0;
            self.output_buf_min_size = info.cbSize.max(512 * 1024);
        }
        Ok(())
    }

    fn try_init_category(
        src_w: u32,
        src_h: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        dxgi_device: Option<(ID3D11Device, ID3D11DeviceContext)>,
        hardware: bool,
    ) -> Result<PartialEncoder, CaptureError> {
        unsafe {
            let out_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_H264,
            };
            let flags = if hardware {
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER
            } else {
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER
            };

            let mut pp_activates: *mut Option<IMFActivate> = null_mut();
            let mut count = 0u32;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags,
                None,
                Some(&out_info),
                &mut pp_activates,
                &mut count,
            )
            .map_err(|e| CaptureError::Failed(format!("MFTEnumEx failed: {e}")))?;

            if count == 0 || pp_activates.is_null() {
                if !pp_activates.is_null() {
                    CoTaskMemFree(Some(pp_activates as *const _));
                }
                return Err(CaptureError::Failed("No matching H.264 MFT found".into()));
            }

            let activates = std::slice::from_raw_parts_mut(pp_activates, count as usize);
            let mut last_err = CaptureError::Failed("All H.264 MFTs failed initialization".into());
            let mut chosen: Option<PartialEncoder> = None;

            for slot in activates.iter_mut() {
                let Some(activate) = slot.take() else {
                    continue;
                };
                if chosen.is_none() {
                    match Self::activate_and_configure(
                        &activate,
                        src_w,
                        src_h,
                        width,
                        height,
                        fps,
                        bitrate,
                        dxgi_device.clone(),
                        hardware,
                    ) {
                        Ok(enc) => chosen = Some(enc),
                        Err(e) => {
                            debug!("Skipped H.264 MFT candidate (hardware={hardware}): {e}");
                            let _ = activate.ShutdownObject();
                            last_err = e;
                        }
                    }
                }
            }
            CoTaskMemFree(Some(pp_activates as *const _));
            chosen.ok_or(last_err)
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn activate_and_configure(
        activate: &IMFActivate,
        src_w: u32,
        src_h: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        dxgi_device: Option<(ID3D11Device, ID3D11DeviceContext)>,
        hardware: bool,
    ) -> Result<PartialEncoder, CaptureError> {
        let transform: IMFTransform = activate
            .ActivateObject()
            .map_err(|e| CaptureError::Failed(format!("ActivateObject failed: {e}")))?;

        let attrs = transform.GetAttributes().ok();
        let is_async = attrs
            .as_ref()
            .and_then(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC).ok())
            .unwrap_or(0)
            != 0;
        if is_async {
            if let Some(a) = attrs.as_ref() {
                a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .map_err(|e| CaptureError::Failed(format!("Unlock async MFT failed: {e}")))?;
            }
        }
        let event_gen = if is_async {
            Some(
                transform
                    .cast::<IMFMediaEventGenerator>()
                    .map_err(|e| CaptureError::Failed(format!("QI IMFMediaEventGenerator failed: {e}")))?,
            )
        } else {
            None
        };

        let mut in_ids = [0u32; 1];
        let mut out_ids = [0u32; 1];
        let (input_stream_id, output_stream_id) =
            if transform.GetStreamIDs(&mut in_ids, &mut out_ids).is_ok() {
                (in_ids[0], out_ids[0])
            } else {
                (0, 0)
            };

        // Bind D3D11 device manager if MFT is D3D11-aware and we have a DXGI device.
        let mut dxgi_mgr: Option<IMFDXGIDeviceManager> = None;
        let mut gpu_conv: Option<GpuBgraToNv12> = None;
        let d3d11_aware = attrs
            .as_ref()
            .and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok())
            .unwrap_or(0)
            != 0;
        if hardware && d3d11_aware {
            if let Some((dev, ctx)) = dxgi_device {
                if let Ok(conv) = GpuBgraToNv12::new(dev.clone(), ctx, src_w, src_h, width, height) {
                    let mut reset_token = 0u32;
                    let mut mgr_opt = None;
                    if MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr_opt).is_ok() {
                        if let Some(mgr) = mgr_opt {
                            if mgr.ResetDevice(&dev, reset_token).is_ok()
                                && transform
                                    .ProcessMessage(
                                        MFT_MESSAGE_SET_D3D_MANAGER,
                                        mgr.as_raw() as usize,
                                    )
                                    .is_ok()
                            {
                                dxgi_mgr = Some(mgr);
                                gpu_conv = Some(conv);
                            }
                        }
                    }
                }
            }
        }

        let codec_api = transform.cast::<ICodecAPI>().ok();
        if let Some(api) = codec_api.as_ref() {
            // Configure low-latency zero-B-frame near-original quality encoding before setting media types.
            let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
            let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
            let _ = api.SetValue(&CODECAPI_AVEncH264CABACEnable, &VARIANT::from(true));
            let _ = api.SetValue(
                &CODECAPI_AVEncCommonRateControlMode,
                &VARIANT::from(eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32),
            );
            let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate));
            let _ = api.SetValue(
                &CODECAPI_AVEncCommonMaxBitRate,
                &VARIANT::from((bitrate as u64 * 3 / 2).min(120_000_000) as u32),
            );
            let _ = api.SetValue(&CODECAPI_AVEncCommonQuality, &VARIANT::from(98u32));
            let _ = api.SetValue(&CODECAPI_AVEncCommonQualityVsSpeed, &VARIANT::from(70u32));
            let _ = api.SetValue(&CODECAPI_AVEncVideoMinQP, &VARIANT::from(4u32));
            let _ = api.SetValue(&CODECAPI_AVEncVideoMaxQP, &VARIANT::from(18u32));
            let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(fps * 2));
        }

        // Output type: H.264 Annex-B (try High -> Main -> Base profile)
        let mut out_set = false;
        let mut last_out_err = String::new();
        for profile in [
            eAVEncH264VProfile_High.0 as u32,
            eAVEncH264VProfile_Main.0 as u32,
            eAVEncH264VProfile_Base.0 as u32,
        ] {
            let out_type: IMFMediaType = MFCreateMediaType()
                .map_err(|e| CaptureError::Failed(format!("MFCreateMediaType(out) failed: {e}")))?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
            out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).ok();
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate).ok();
            out_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .ok();
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height)).ok();
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1)).ok();
            out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, profile).ok();
            out_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MF_VIDEO_PRIMARIES_BT709).ok();
            out_type.SetUINT32(&MF_MT_YUV_MATRIX, MF_VIDEO_TRANSFER_MATRIX_BT709).ok();
            out_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MF_NOMINAL_RANGE_16_235).ok();
            match transform.SetOutputType(output_stream_id, &out_type, 0) {
                Ok(()) => {
                    out_set = true;
                    break;
                }
                Err(e) => last_out_err = e.to_string(),
            }
        }
        if !out_set {
            return Err(CaptureError::Failed(format!(
                "SetOutputType(H264) failed: {last_out_err}"
            )));
        }

        // Input type: NV12 progressive BT.709
        let in_type: IMFMediaType = MFCreateMediaType()
            .map_err(|e| CaptureError::Failed(format!("MFCreateMediaType(in) failed: {e}")))?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).ok();
        in_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .ok();
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height)).ok();
        in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1)).ok();
        in_type.SetUINT32(&MF_MT_DEFAULT_STRIDE, width).ok();
        in_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MF_VIDEO_PRIMARIES_BT709).ok();
        in_type.SetUINT32(&MF_MT_YUV_MATRIX, MF_VIDEO_TRANSFER_MATRIX_BT709).ok();
        in_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MF_NOMINAL_RANGE_16_235).ok();
        transform
            .SetInputType(input_stream_id, &in_type, 0)
            .map_err(|e| CaptureError::Failed(format!("SetInputType(NV12) failed: {e}")))?;

        // Re-apply key CodecAPI settings after media types (Microsoft SW MFT & some IHVs apply after SetInputType).
        if let Some(api) = codec_api.as_ref() {
            let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
            let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
            let _ = api.SetValue(&CODECAPI_AVEncH264CABACEnable, &VARIANT::from(true));
            if api
                .SetValue(
                    &CODECAPI_AVEncCommonRateControlMode,
                    &VARIANT::from(eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32),
                )
                .is_err()
            {
                let _ = api.SetValue(
                    &CODECAPI_AVEncCommonRateControlMode,
                    &VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
                );
            }
            let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate));
            let _ = api.SetValue(
                &CODECAPI_AVEncCommonMaxBitRate,
                &VARIANT::from((bitrate as u64 * 3 / 2).min(120_000_000) as u32),
            );
            let _ = api.SetValue(&CODECAPI_AVEncCommonQuality, &VARIANT::from(98u32));
            let _ = api.SetValue(&CODECAPI_AVEncCommonQualityVsSpeed, &VARIANT::from(70u32));
            let _ = api.SetValue(&CODECAPI_AVEncVideoMinQP, &VARIANT::from(4u32));
            let _ = api.SetValue(&CODECAPI_AVEncVideoMaxQP, &VARIANT::from(18u32));
            let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(fps * 2));
        }

        let info = transform
            .GetOutputStreamInfo(output_stream_id)
            .map_err(|e| CaptureError::Failed(format!("GetOutputStreamInfo failed: {e}")))?;
        let flags = info.dwFlags;
        let provides_samples = (flags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0
            || (flags & (MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)) != 0;
        let output_buf_min_size = info.cbSize.max(512 * 1024);

        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .map_err(|e| CaptureError::Failed(format!("BEGIN_STREAMING failed: {e}")))?;
        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .map_err(|e| CaptureError::Failed(format!("START_OF_STREAM failed: {e}")))?;

        Ok(PartialEncoder {
            transform,
            event_gen,
            codec_api,
            dxgi_mgr,
            gpu_conv,
            #[cfg(test)]
            is_hardware: hardware,
            is_async,
            provides_samples,
            input_stream_id,
            output_stream_id,
            output_buf_min_size,
            width,
            height,
            fps,
            bitrate,
        })
    }
}

impl Drop for MfH264Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

struct PartialEncoder {
    transform: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    dxgi_mgr: Option<IMFDXGIDeviceManager>,
    gpu_conv: Option<GpuBgraToNv12>,
    #[cfg(test)]
    is_hardware: bool,
    is_async: bool,
    provides_samples: bool,
    input_stream_id: u32,
    output_stream_id: u32,
    output_buf_min_size: u32,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
}

impl PartialEncoder {
    fn with_guards(self, mf: MfGuard, com: ComGuard) -> MfH264Encoder {
        MfH264Encoder {
            transform: self.transform,
            event_gen: self.event_gen,
            codec_api: self.codec_api,
            dxgi_mgr: self.dxgi_mgr,
            gpu_conv: self.gpu_conv,
            #[cfg(test)]
            is_hardware: self.is_hardware,
            is_async: self.is_async,
            provides_samples: self.provides_samples,
            input_stream_id: self.input_stream_id,
            output_stream_id: self.output_stream_id,
            output_buf_min_size: self.output_buf_min_size,
            pending_need_input: 0,
            width: self.width,
            height: self.height,
            fps: self.fps,
            bitrate: self.bitrate,
            frame_index: 0,
            force_next_keyframe: true,
            cached_sps: Vec::new(),
            cached_pps: Vec::new(),
            nv12_scratch: Vec::new(),
            _mf: mf,
            _com: com,
        }
    }
}

enum PullOutput {
    Frame(EncodedH264Frame),
    NeedMoreInput,
    StreamChange,
}

fn next_event_nonblocking(event_gen: &IMFMediaEventGenerator) -> Result<Option<u32>, CaptureError> {
    unsafe {
        match event_gen.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
            Ok(ev) => {
                let t = ev
                    .GetType()
                    .map_err(|e| CaptureError::Failed(format!("IMFMediaEvent::GetType failed: {e}")))?;
                Ok(Some(t))
            }
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => Ok(None),
            Err(e) => Err(CaptureError::Failed(format!("GetEvent(NO_WAIT) failed: {e}"))),
        }
    }
}

/// Optional standalone hardware D3D11 device (used only in tests).
#[cfg(test)]
fn create_test_d3d11_device() -> Option<(ID3D11Device, ID3D11DeviceContext)> {
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        D3D11_SDK_VERSION,
    };
    unsafe {
        let levels = [D3D_FEATURE_LEVEL_11_0];
        let mut dev = None;
        let mut ctx = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )
        .ok()?;
        Some((dev?, ctx?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use windows::Win32::Media::MediaFoundation::{
        MFT_CATEGORY_VIDEO_DECODER, MFT_MESSAGE_COMMAND_DRAIN,
    };

    /// Decode an Annex-B H.264 stream back to NV12 using Windows Media Foundation H.264 Decoder
    /// so tests verify ACTUAL visual pixel accuracy (zero stripes, zero color swap, zero corruption).
    fn mf_decode_h264_to_nv12(
        packets: &[EncodedH264Frame],
        width: u32,
        height: u32,
    ) -> Result<Vec<Vec<u8>>, String> {
        let _com = ComGuard::init();
        let _mf = MfGuard::init().map_err(|e| e.to_string())?;
        unsafe {
            let in_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_H264,
            };
            let out_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_NV12,
            };
            let mut pp_act: *mut Option<IMFActivate> = null_mut();
            let mut count = 0u32;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_DECODER,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&in_info),
                Some(&out_info),
                &mut pp_act,
                &mut count,
            )
            .map_err(|e| format!("MFTEnumEx decoder failed: {e}"))?;
            if count == 0 || pp_act.is_null() {
                return Err("No MF H.264 decoder found".into());
            }
            let slice = std::slice::from_raw_parts_mut(pp_act, count as usize);
            let act = slice[0].take().ok_or("Empty decoder activate")?;
            for s in slice.iter_mut() {
                let _ = s.take();
            }
            CoTaskMemFree(Some(pp_act as *const _));

            let dec: IMFTransform = act
                .ActivateObject()
                .map_err(|e| format!("Activate decoder failed: {e}"))?;

            let in_type = MFCreateMediaType().map_err(|e| e.to_string())?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).ok();
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height)).ok();
            dec.SetInputType(0, &in_type, 0)
                .map_err(|e| format!("Decoder SetInputType failed: {e}"))?;

            let set_nv12_out = |dec: &IMFTransform| -> Result<(), String> {
                for idx in 0..16 {
                    let Ok(avail) = dec.GetOutputAvailableType(0, idx) else {
                        break;
                    };
                    if avail.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                        dec.SetOutputType(0, &avail, 0)
                            .map_err(|e| format!("Decoder SetOutputType failed: {e}"))?;
                        return Ok(());
                    }
                }
                Err("Decoder does not offer NV12".into())
            };
            set_nv12_out(&dec)?;
            dec.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|e| e.to_string())?;
            dec.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|e| e.to_string())?;

            let mut decoded_frames: Vec<Vec<u8>> = Vec::new();
            let drain_outputs = |dec: &IMFTransform, out: &mut Vec<Vec<u8>>| -> Result<(), String> {
                loop {
                    let info = dec.GetOutputStreamInfo(0).map_err(|e| e.to_string())?;
                    let provides = (info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0
                        || (info.dwFlags & (MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)) != 0;
                    let pre = if provides {
                        None
                    } else {
                        let s = MFCreateSample().map_err(|e| e.to_string())?;
                        let b = MFCreateMemoryBuffer(info.cbSize.max(width * height * 2))
                            .map_err(|e| e.to_string())?;
                        s.AddBuffer(&b).map_err(|e| e.to_string())?;
                        Some(s)
                    };
                    let mut ob = MFT_OUTPUT_DATA_BUFFER {
                        dwStreamID: 0,
                        pSample: ManuallyDrop::new(pre),
                        dwStatus: 0,
                        pEvents: ManuallyDrop::new(None),
                    };
                    let mut status = 0u32;
                    let r = dec.ProcessOutput(0, std::slice::from_mut(&mut ob), &mut status);
                    let sample = ManuallyDrop::into_inner(ob.pSample);
                    let _ev = ManuallyDrop::into_inner(ob.pEvents);
                    match r {
                        Ok(()) => {
                            if let Some(s) = sample {
                                let buf = s.ConvertToContiguousBuffer().map_err(|e| e.to_string())?;
                                let mut ptr = null_mut();
                                let mut len = 0u32;
                                buf.Lock(&mut ptr, None, Some(&mut len))
                                    .map_err(|e| e.to_string())?;
                                if !ptr.is_null() && len > 0 {
                                    out.push(std::slice::from_raw_parts(ptr, len as usize).to_vec());
                                }
                                let _ = buf.Unlock();
                            }
                        }
                        Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                            set_nv12_out(dec)?;
                        }
                        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                        Err(e) => return Err(format!("Decoder ProcessOutput failed: {e}")),
                    }
                }
                Ok(())
            };

            for pkt in packets {
                let s = MFCreateSample().map_err(|e| e.to_string())?;
                let b = MFCreateMemoryBuffer(pkt.data.len() as u32).map_err(|e| e.to_string())?;
                let mut ptr = null_mut();
                b.Lock(&mut ptr, None, None).map_err(|e| e.to_string())?;
                std::ptr::copy_nonoverlapping(pkt.data.as_ptr(), ptr, pkt.data.len());
                let _ = b.Unlock();
                b.SetCurrentLength(pkt.data.len() as u32)
                    .map_err(|e| e.to_string())?;
                s.AddBuffer(&b).map_err(|e| e.to_string())?;
                dec.ProcessInput(0, &s, 0)
                    .map_err(|e| format!("Decoder ProcessInput failed: {e}"))?;
                drain_outputs(&dec, &mut decoded_frames)?;
            }
            let _ = dec.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
            drain_outputs(&dec, &mut decoded_frames)?;
            Ok(decoded_frames)
        }
    }

    fn nv12_pixel_rgb_bt709(nv12: &[u8], w: usize, h: usize, x: usize, y: usize) -> (u8, u8, u8) {
        let y_val = nv12[y * w + x] as f64;
        let uv_off = w * h + (y / 2) * w + (x & !1);
        let u_val = nv12[uv_off] as f64 - 128.0;
        let v_val = nv12[uv_off + 1] as f64 - 128.0;
        let c = (y_val - 16.0) * (255.0 / 219.0);
        let r = (c + 1.5748 * v_val * (255.0 / 224.0)).round().clamp(0.0, 255.0) as u8;
        let g = (c - 0.1873 * u_val * (255.0 / 224.0) - 0.4681 * v_val * (255.0 / 224.0))
            .round()
            .clamp(0.0, 255.0) as u8;
        let b = (c + 1.8556 * u_val * (255.0 / 224.0)).round().clamp(0.0, 255.0) as u8;
        (r, g, b)
    }

    #[test]
    fn h264_encoder_roundtrips_accurate_color_quadrants_without_stripes() {
        let w = 1280u32;
        let h = 720u32;
        // Include realistic padded DXGI RowPitch stride to catch stride bugs.
        let stride = (w as usize) * 4 + 256;
        let d3d = create_test_d3d11_device();
        let mut enc = MfH264Encoder::new(w, h, w, h, 60, default_lan_bitrate(w, h), d3d)
            .expect("MF H.264 encoder should initialize on Windows");

        // Build a 4-quadrant color pattern:
        // Top-Left: Red (220, 30, 30)   | Top-Right: Green (30, 210, 40)
        // Bot-Left: Blue (30, 50, 220)  | Bot-Right: White (235, 235, 235)
        let mut bgra = vec![0u8; stride * (h as usize)];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let off = y * stride + x * 4;
                let (r, g, b) = match (x < (w as usize) / 2, y < (h as usize) / 2) {
                    (true, true) => (220u8, 30u8, 30u8),
                    (false, true) => (30u8, 210u8, 40u8),
                    (true, false) => (30u8, 50u8, 220u8),
                    (false, false) => (235u8, 235u8, 235u8),
                };
                bgra[off] = b;
                bgra[off + 1] = g;
                bgra[off + 2] = r;
                bgra[off + 3] = 255;
            }
        }

        let mut packets = Vec::new();
        let t0 = Instant::now();
        for i in 0..10u64 {
            // Move a small dark cursor-like box in the center so P-frames carry real deltas.
            let box_x = 600 + (i as usize) * 8;
            for dy in 340..380 {
                for dx in box_x..box_x + 40 {
                    let off = dy * stride + dx * 4;
                    bgra[off] = 20;
                    bgra[off + 1] = 20;
                    bgra[off + 2] = 20;
                }
            }
            if let Some(pkt) = enc
                .encode_bgra(&bgra, w as usize, h as usize, stride, i * 16_666)
                .expect("encode_bgra should succeed")
            {
                packets.push(pkt);
            }
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(!packets.is_empty(), "Encoder must produce H.264 packets");
        assert!(packets[0].is_keyframe, "First packet must be a keyframe");
        let codec = parse_avc_codec_string(&packets[0].data)
            .expect("First keyframe must include Annex-B SPS NAL");
        assert!(codec.starts_with("avc1."), "Unexpected codec string: {codec}");
        eprintln!(
            "MF H.264 ({}, gpu_in={}): {} packets in {:.1}ms ({:.2} ms/f), codec={}, key={}B, last_delta={}B",
            if enc.is_hardware() { "HW" } else { "SW" },
            enc.uses_gpu_input(),
            packets.len(),
            elapsed_ms,
            elapsed_ms / 10.0,
            codec,
            packets[0].data.len(),
            packets.last().unwrap().data.len(),
        );

        let decoded = mf_decode_h264_to_nv12(&packets, w, h)
            .expect("Windows MF H.264 decoder should decode our Annex-B stream");
        assert!(!decoded.is_empty(), "Decoder must emit at least one frame");
        let frame = decoded.last().unwrap();
        assert!(frame.len() >= (w as usize) * (h as usize) * 3 / 2);

        // Verify all 4 quadrants match expected RGB closely (no stripes, no swapped channels!)
        let checks = [
            ("Top-Left Red", 200usize, 150usize, (220u8, 30u8, 30u8)),
            ("Top-Right Green", 1000usize, 150usize, (30u8, 210u8, 40u8)),
            ("Bot-Left Blue", 200usize, 550usize, (30u8, 50u8, 220u8)),
            ("Bot-Right White", 1000usize, 550usize, (235u8, 235u8, 235u8)),
        ];
        for (name, x, y, (er, eg, eb)) in checks {
            let (r, g, b) = nv12_pixel_rgb_bt709(frame, w as usize, h as usize, x, y);
            assert!(
                r.abs_diff(er) <= 18 && g.abs_diff(eg) <= 18 && b.abs_diff(eb) <= 18,
                "{name} mismatch at ({x},{y}): got ({r},{g},{b}), expected ({er},{eg},{eb})"
            );
        }
    }

    #[test]
    fn h264_gpu_d3d11_texture_roundtrips_accurate_colors() {
        use windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA;
        let Some((dev, ctx)) = create_test_d3d11_device() else {
            return;
        };
        let w = 1920u32;
        let h = 1080u32;
        let mut enc = MfH264Encoder::new(
            w,
            h,
            w,
            h,
            60,
            default_lan_bitrate(w, h),
            Some((dev.clone(), ctx.clone())),
        )
        .expect("MF H.264 encoder init");
        if !enc.uses_gpu_input() {
            eprintln!("GPU zero-copy input unavailable on this host, skipping GPU texture check");
            return;
        }

        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let off = (y * (w as usize) + x) * 4;
                let (r, g, b) = match (x < (w as usize) / 2, y < (h as usize) / 2) {
                    (true, true) => (220u8, 30u8, 30u8),
                    (false, true) => (30u8, 210u8, 40u8),
                    (true, false) => (30u8, 50u8, 220u8),
                    (false, false) => (235u8, 235u8, 235u8),
                };
                bgra[off] = b;
                bgra[off + 1] = g;
                bgra[off + 2] = r;
                bgra[off + 3] = 255;
            }
        }

        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init_data = D3D11_SUBRESOURCE_DATA {
            pSysMem: bgra.as_ptr() as *const _,
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        unsafe {
            dev.CreateTexture2D(&tex_desc, Some(&init_data), Some(&mut tex))
                .expect("CreateTexture2D test bgra");
        }
        let tex = tex.unwrap();

        let mut packets = Vec::new();
        let t0 = Instant::now();
        for i in 0..10u64 {
            if let Some(pkt) = enc
                .encode_d3d11_texture(&tex, i * 16_666)
                .expect("encode_d3d11_texture should succeed")
            {
                packets.push(pkt);
            }
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(!packets.is_empty());
        assert!(packets[0].is_keyframe);
        eprintln!(
            "MF H.264 1080p ZERO-COPY GPU: {} packets in {:.1}ms ({:.2} ms/f), key={}B, delta={}B",
            packets.len(),
            elapsed_ms,
            elapsed_ms / 10.0,
            packets[0].data.len(),
            packets.last().unwrap().data.len(),
        );

        let decoded = mf_decode_h264_to_nv12(&packets, w, h).expect("MF decode GPU stream");
        assert!(!decoded.is_empty());
        let frame = decoded.last().unwrap();
        let checks = [
            ("GPU TL Red", 300usize, 200usize, (220u8, 30u8, 30u8)),
            ("GPU TR Green", 1500usize, 200usize, (30u8, 210u8, 40u8)),
            ("GPU BL Blue", 300usize, 800usize, (30u8, 50u8, 220u8)),
            ("GPU BR White", 1500usize, 800usize, (235u8, 235u8, 235u8)),
        ];
        for (name, x, y, (er, eg, eb)) in checks {
            let (r, g, b) = nv12_pixel_rgb_bt709(frame, w as usize, h as usize, x, y);
            assert!(
                r.abs_diff(er) <= 20 && g.abs_diff(eg) <= 20 && b.abs_diff(eb) <= 20,
                "{name} mismatch at ({x},{y}): got ({r},{g},{b}), expected ({er},{eg},{eb})"
            );
        }
    }

    #[test]
    fn h264_encoder_without_d3d_device_roundtrips_cleanly() {
        // Exercises the exact GDI / indirect-display fallback path where `dxgi_device` is `None`.
        let w = 1920u32;
        let h = 1080u32;
        let stride = (w as usize) * 4;
        let t_init = Instant::now();
        let mut enc = MfH264Encoder::new(w, h, w, h, 60, default_lan_bitrate(w, h), None)
            .expect("MF H.264 encoder without D3D11 device should initialize");
        let init_ms = t_init.elapsed().as_secs_f64() * 1000.0;
        assert!(!enc.uses_gpu_input());

        let mut bgra = vec![0u8; stride * (h as usize)];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let off = y * stride + x * 4;
                bgra[off] = 40;
                bgra[off + 1] = if x < (w as usize) / 2 { 180 } else { 60 };
                bgra[off + 2] = if y < (h as usize) / 2 { 200 } else { 50 };
                bgra[off + 3] = 255;
            }
        }

        let mut packets = Vec::new();
        let t_enc = Instant::now();
        for i in 0..6u64 {
            if let Some(pkt) = enc
                .encode_bgra(&bgra, w as usize, h as usize, stride, i * 16_666)
                .expect("CPU-NV12 encode_bgra without D3D11 device should succeed")
            {
                packets.push(pkt);
            }
        }
        let enc_ms = t_enc.elapsed().as_secs_f64() * 1000.0;
        assert!(!packets.is_empty(), "Encoder must emit at least one H.264 packet");
        assert!(packets[0].is_keyframe, "First packet must be a keyframe");
        eprintln!(
            "MF H.264 1080p CPU-NV12 (hw={}, init={:.1}ms, 6f={:.1}ms, pkts={}, key={}B)",
            enc.is_hardware(),
            init_ms,
            enc_ms,
            packets.len(),
            packets[0].data.len()
        );
    }
}
