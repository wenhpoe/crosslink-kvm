use crosslink_protocol::DesktopCursorShape;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ColorType, ImageEncoder};
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;
use windows_sys::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, GetIconInfo, LoadCursorW, CURSORINFO, CURSOR_SHOWING, HCURSOR, ICONINFO,
    IDC_APPSTARTING, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO, IDC_PERSON,
    IDC_PIN, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_UPARROW,
    IDC_WAIT,
};

const MAX_CUSTOM_CURSOR_DIM: i32 = 128;
const MAX_CUSTOM_CURSOR_PNG_BYTES: usize = 64 * 1024;

struct BitmapGuard(HBITMAP);
impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                DeleteObject(self.0);
            }
        }
    }
}

/// Fast, zero-leak Windows OS cursor shape sampler.
/// Matches standard system cursors in O(1) via cached shared `HCURSOR` handles (<5us)
/// and extracts RGBA PNG + hotspot for application-defined custom cursors.
pub struct CursorShapeSampler {
    std_handles: Vec<(isize, DesktopCursorShape)>,
    initialized: bool,
    last_visible: bool,
    last_hcursor: isize,
    last_shape: DesktopCursorShape,
}

impl Default for CursorShapeSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorShapeSampler {
    pub fn new() -> Self {
        let std_table: &[(*const u16, DesktopCursorShape)] = &[
            (IDC_ARROW, DesktopCursorShape::Default),
            (IDC_IBEAM, DesktopCursorShape::Text),
            (IDC_HAND, DesktopCursorShape::Pointer),
            (IDC_CROSS, DesktopCursorShape::Crosshair),
            (IDC_WAIT, DesktopCursorShape::Wait),
            (IDC_APPSTARTING, DesktopCursorShape::Progress),
            (IDC_SIZEALL, DesktopCursorShape::Move),
            (IDC_SIZENS, DesktopCursorShape::NsResize),
            (IDC_SIZEWE, DesktopCursorShape::EwResize),
            (IDC_SIZENWSE, DesktopCursorShape::NwseResize),
            (IDC_SIZENESW, DesktopCursorShape::NeswResize),
            (IDC_NO, DesktopCursorShape::NotAllowed),
            (IDC_HELP, DesktopCursorShape::Help),
            (IDC_UPARROW, DesktopCursorShape::Default),
            (IDC_PIN, DesktopCursorShape::Pointer),
            (IDC_PERSON, DesktopCursorShape::Pointer),
        ];
        let mut std_handles = Vec::with_capacity(std_table.len());
        unsafe {
            for (idc, shape) in std_table {
                let h = LoadCursorW(null_mut(), *idc);
                if !h.is_null() {
                    std_handles.push((h as isize, shape.clone()));
                }
            }
        }
        Self {
            std_handles,
            initialized: false,
            last_visible: true,
            last_hcursor: 0,
            last_shape: DesktopCursorShape::Default,
        }
    }

    /// Sample the current Windows cursor shape. Returns `Some(shape)` on the first sample
    /// or whenever the visible cursor appearance actually changed.
    pub fn sample_if_changed(&mut self) -> Option<DesktopCursorShape> {
        let (visible, hcursor) = unsafe {
            let mut ci: CURSORINFO = std::mem::zeroed();
            ci.cbSize = size_of::<CURSORINFO>() as u32;
            if GetCursorInfo(&mut ci) == 0 {
                return None;
            }
            let vis = (ci.flags & CURSOR_SHOWING) != 0 && !ci.hCursor.is_null();
            (vis, if vis { ci.hCursor } else { null_mut() })
        };

        let raw = hcursor as isize;
        if self.initialized && visible == self.last_visible && raw == self.last_hcursor {
            return None;
        }
        self.last_visible = visible;
        self.last_hcursor = raw;

        let shape = if !visible {
            DesktopCursorShape::Hidden
        } else if let Some((_, matched)) = self.std_handles.iter().find(|(h, _)| *h == raw) {
            matched.clone()
        } else {
            extract_custom_cursor(hcursor).unwrap_or(DesktopCursorShape::Default)
        };

        if !self.initialized || shape != self.last_shape {
            self.initialized = true;
            self.last_shape = shape.clone();
            Some(shape)
        } else {
            None
        }
    }
}

fn read_bitmap_bgra32(hbm: HBITMAP, width: i32, height: i32) -> Option<Vec<u8>> {
    if hbm.is_null() || width <= 0 || height <= 0 {
        return None;
    }
    let mut buf = vec![0u8; (width as usize) * (height as usize) * 4];
    unsafe {
        let dc = GetDC(null_mut());
        if dc.is_null() {
            return None;
        }
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = width;
        bmi.bmiHeader.biHeight = -height; // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        let lines = GetDIBits(
            dc,
            hbm,
            0,
            height as u32,
            buf.as_mut_ptr() as *mut c_void,
            &mut bmi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(null_mut(), dc);
        if lines == 0 {
            return None;
        }
    }
    Some(buf)
}

fn extract_custom_cursor(hcursor: HCURSOR) -> Option<DesktopCursorShape> {
    if hcursor.is_null() {
        return None;
    }
    let mut ii: ICONINFO = unsafe { std::mem::zeroed() };
    if unsafe { GetIconInfo(hcursor, &mut ii) } == 0 {
        return None;
    }
    let _mask_guard = BitmapGuard(ii.hbmMask);
    let _color_guard = BitmapGuard(ii.hbmColor);

    let (width, height, rgba) = if !ii.hbmColor.is_null() {
        let mut bm: BITMAP = unsafe { std::mem::zeroed() };
        if unsafe {
            GetObjectW(
                ii.hbmColor as *mut c_void,
                size_of::<BITMAP>() as i32,
                (&mut bm as *mut BITMAP) as *mut c_void,
            )
        } == 0
        {
            return None;
        }
        let w = bm.bmWidth;
        let h = bm.bmHeight.abs();
        if !(1..=MAX_CUSTOM_CURSOR_DIM).contains(&w) || !(1..=MAX_CUSTOM_CURSOR_DIM).contains(&h) {
            return None;
        }
        let mut pixels = read_bitmap_bgra32(ii.hbmColor, w, h)?;
        let has_alpha = pixels.chunks_exact(4).any(|px| px[3] != 0);
        if !has_alpha {
            if let Some(mask) = read_bitmap_bgra32(ii.hbmMask, w, h) {
                for (px, m) in pixels.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                    let mask_transparent = (m[0] | m[1] | m[2]) != 0;
                    px[3] = if mask_transparent { 0 } else { 255 };
                }
            } else {
                for px in pixels.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
        }
        // Convert BGRA -> RGBA in place.
        for px in pixels.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        (w as u16, h as u16, pixels)
    } else if !ii.hbmMask.is_null() {
        // Monochrome cursor: top half of hbmMask is AND mask, bottom half is XOR mask.
        let mut bm: BITMAP = unsafe { std::mem::zeroed() };
        if unsafe {
            GetObjectW(
                ii.hbmMask as *mut c_void,
                size_of::<BITMAP>() as i32,
                (&mut bm as *mut BITMAP) as *mut c_void,
            )
        } == 0
        {
            return None;
        }
        let w = bm.bmWidth;
        let full_h = bm.bmHeight.abs();
        if full_h < 2 || full_h % 2 != 0 {
            return None;
        }
        let h = full_h / 2;
        if !(1..=MAX_CUSTOM_CURSOR_DIM).contains(&w) || !(1..=MAX_CUSTOM_CURSOR_DIM).contains(&h) {
            return None;
        }
        let mask = read_bitmap_bgra32(ii.hbmMask, w, full_h)?;
        let half_bytes = (w as usize) * (h as usize) * 4;
        let and_plane = &mask[..half_bytes];
        let xor_plane = &mask[half_bytes..half_bytes * 2];
        let mut rgba = vec![0u8; half_bytes];
        for ((a, x), out) in and_plane
            .chunks_exact(4)
            .zip(xor_plane.chunks_exact(4))
            .zip(rgba.chunks_exact_mut(4))
        {
            let and_set = (a[0] | a[1] | a[2]) != 0;
            let xor_set = (x[0] | x[1] | x[2]) != 0;
            match (and_set, xor_set) {
                (false, false) => out.copy_from_slice(&[0, 0, 0, 255]),
                (false, true) => out.copy_from_slice(&[255, 255, 255, 255]),
                (true, false) => out.copy_from_slice(&[0, 0, 0, 0]),
                // Inverted monochrome pixel (e.g. custom XOR I-beam): render high-contrast dark stroke.
                (true, true) => out.copy_from_slice(&[20, 20, 20, 255]),
            }
        }
        (w as u16, h as u16, rgba)
    } else {
        return None;
    };

    let mut png = Vec::with_capacity(2048);
    let enc = PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::NoFilter);
    enc.write_image(&rgba, width as u32, height as u32, ColorType::Rgba8.into())
        .ok()?;
    if png.is_empty() || png.len() > MAX_CUSTOM_CURSOR_PNG_BYTES {
        return None;
    }
    let hotspot_x = (ii.xHotspot as u16).min(width.saturating_sub(1));
    let hotspot_y = (ii.yHotspot as u16).min(height.saturating_sub(1));
    Some(DesktopCursorShape::Custom {
        hotspot_x,
        hotspot_y,
        width,
        height,
        png,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_cursor_handles_load_and_sampler_is_idempotent() {
        let mut sampler = CursorShapeSampler::new();
        assert!(
            !sampler.std_handles.is_empty(),
            "standard Windows system cursor handles should load"
        );
        // First call samples initial cursor (or returns None in headless CI session without desktop).
        let first = sampler.sample_if_changed();
        if let Some(DesktopCursorShape::Custom {
            hotspot_x,
            hotspot_y,
            width,
            height,
            png,
        }) = &first
        {
            assert!(*width >= 1 && *width <= 128);
            assert!(*height >= 1 && *height <= 128);
            assert!(hotspot_x < width && hotspot_y < height);
            assert!(!png.is_empty());
        }
        // Immediate second call without cursor change must return None (O(1) fast path).
        if first.is_some() {
            assert_eq!(sampler.sample_if_changed(), None);
        }
    }
}
