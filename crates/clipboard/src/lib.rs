use arboard::{Clipboard, ImageData};
use image::{ImageBuffer, ImageFormat, Rgba};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use thiserror::Error;
use tracing::{debug, warn};

#[derive(Debug, Error)]
pub enum ClipboardError {
    #[error("clipboard unavailable: {0}")]
    Unavailable(String),
    #[error("image codec error: {0}")]
    ImageCodec(String),
    #[error("clipboard payload too large ({0} bytes)")]
    TooLarge(usize),
}

#[derive(Debug, Clone)]
pub enum LocalClipboardItem {
    Text {
        text: String,
        hash: [u8; 32],
    },
    ImagePng {
        width: u32,
        height: u32,
        png_bytes: Vec<u8>,
        hash: [u8; 32],
    },
    Files {
        paths: Vec<PathBuf>,
        hash: [u8; 32],
    },
}

impl LocalClipboardItem {
    pub fn hash(&self) -> [u8; 32] {
        match self {
            LocalClipboardItem::Text { hash, .. } => *hash,
            LocalClipboardItem::ImagePng { hash, .. } => *hash,
            LocalClipboardItem::Files { hash, .. } => *hash,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClipboardOptions {
    pub sync_text: bool,
    pub sync_image: bool,
    pub sync_files: bool,
    pub max_image_bytes: usize,
    pub poll_interval_ms: u64,
}

impl Default for ClipboardOptions {
    fn default() -> Self {
        Self {
            sync_text: true,
            sync_image: true,
            sync_files: true,
            max_image_bytes: 12 * 1024 * 1024, // 12 MiB
            poll_interval_ms: 400,
        }
    }
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Loop-free cross-platform clipboard manager.
pub struct ClipboardManager {
    options: Arc<Mutex<ClipboardOptions>>,
    suppressed_hash: Arc<Mutex<Option<([u8; 32], Instant)>>>,
    last_observed_hash: Arc<Mutex<Option<[u8; 32]>>>,
    running: Arc<AtomicBool>,
}

impl ClipboardManager {
    pub fn new(options: ClipboardOptions) -> Self {
        Self {
            options: Arc::new(Mutex::new(options)),
            suppressed_hash: Arc::new(Mutex::new(None)),
            last_observed_hash: Arc::new(Mutex::new(None)),
            running: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn update_options(&self, options: ClipboardOptions) {
        *self.options.lock() = options;
    }

    /// Apply text from a remote peer while marking its hash to prevent echo loops.
    pub fn write_remote_text(&self, text: &str, remote_hash: [u8; 32]) -> Result<(), ClipboardError> {
        let local_hash = sha256_bytes(text.as_bytes());
        self.suppress_hashes(remote_hash, local_hash);

        let mut cb = Clipboard::new().map_err(|e| ClipboardError::Unavailable(e.to_string()))?;
        cb.set_text(text.to_string())
            .map_err(|e| ClipboardError::Unavailable(e.to_string()))?;
        Ok(())
    }

    /// Apply a PNG image from a remote peer while preventing echo loops.
    pub fn write_remote_image_png(
        &self,
        png_bytes: &[u8],
        remote_hash: [u8; 32],
    ) -> Result<(), ClipboardError> {
        let dyn_img = image::load_from_memory_with_format(png_bytes, ImageFormat::Png)
            .map_err(|e| ClipboardError::ImageCodec(e.to_string()))?;
        let rgba = dyn_img.to_rgba8();
        let (width, height) = rgba.dimensions();
        let raw = rgba.into_raw();
        let raw_hash = hash_rgba(width, height, &raw);
        self.suppress_hashes(remote_hash, raw_hash);

        let mut cb = Clipboard::new().map_err(|e| ClipboardError::Unavailable(e.to_string()))?;
        cb.set_image(ImageData {
            width: width as usize,
            height: height as usize,
            bytes: Cow::Owned(raw),
        })
        .map_err(|e| ClipboardError::Unavailable(e.to_string()))?;
        Ok(())
    }

    /// Put received file paths onto the OS file clipboard (`CF_HDROP` on Windows,
    /// native `NSPasteboard` file URLs on macOS) so the user can press Ctrl+V / Cmd+V
    /// directly into Explorer, Finder, Desktop, or chat/browser apps.
    pub fn write_remote_files(&self, paths: &[PathBuf]) -> Result<(), ClipboardError> {
        let hash = hash_file_paths(paths);
        self.suppress_hashes(hash, hash);

        #[cfg(windows)]
        {
            win_clipboard::set_file_list(paths)?;
            return Ok(());
        }

        #[cfg(target_os = "macos")]
        {
            if mac_clipboard::set_file_list(paths).is_ok() {
                return Ok(());
            }
            let uri_list = paths
                .iter()
                .map(|p| format!("file://{}", p.to_string_lossy()))
                .collect::<Vec<_>>()
                .join("\n");
            let mut cb =
                Clipboard::new().map_err(|e| ClipboardError::Unavailable(e.to_string()))?;
            let _ = cb.set_text(uri_list);
            Ok(())
        }

        #[cfg(not(any(windows, target_os = "macos")))]
        {
            // Fallback on Linux: place newline-separated file URIs in clipboard text.
            let uri_list = paths
                .iter()
                .map(|p| format!("file://{}", p.to_string_lossy()))
                .collect::<Vec<_>>()
                .join("\n");
            let mut cb =
                Clipboard::new().map_err(|e| ClipboardError::Unavailable(e.to_string()))?;
            let _ = cb.set_text(uri_list);
            Ok(())
        }
    }

    fn suppress_hashes(&self, remote_hash: [u8; 32], local_hash: [u8; 32]) {
        *self.suppressed_hash.lock() = Some((remote_hash, Instant::now()));
        *self.last_observed_hash.lock() = Some(local_hash);
    }

    /// Start background clipboard watcher thread that invokes `on_change` whenever
    /// local clipboard content changes (ignoring remote-written items).
    pub fn start_watching<F>(&self, mut on_change: F)
    where
        F: FnMut(LocalClipboardItem) + Send + 'static,
    {
        if self.running.swap(true, Ordering::AcqRel) {
            return;
        }
        let running = self.running.clone();
        let options = self.options.clone();
        let suppressed = self.suppressed_hash.clone();
        let last_observed = self.last_observed_hash.clone();

        let _ = thread::Builder::new()
            .name("crosslink-clipboard-watch".to_string())
            .spawn(move || {
                let mut cb = match Clipboard::new() {
                    Ok(c) => Some(c),
                    Err(err) => {
                        tracing::warn!(target: "crosslink_audit", event = "clipboard.init_failed", error = %err);
                        warn!("Clipboard init warning: {err}");
                        None
                    }
                };

                // Seed initial clipboard hash & OS sequence counter so startup doesn't broadcast stale clipboard.
                let mut last_seq = os_clipboard_change_count();
                if let Some(initial) = read_snapshot(cb.as_mut(), &options.lock(), None) {
                    *last_observed.lock() = Some(initial.hash());
                }

                while running.load(Ordering::Acquire) {
                    let opts = options.lock().clone();
                    thread::sleep(Duration::from_millis(opts.poll_interval_ms.max(200)));
                    if !running.load(Ordering::Acquire) {
                        break;
                    }

                    // Fast-path OS sequence counter check (Windows GetClipboardSequenceNumber /
                    // macOS NSPasteboard.changeCount): when unchanged, do ZERO clipboard locks,
                    // ZERO bitmap copies, and ZERO PNG encoding (0% idle CPU!).
                    if let Some(cur_seq) = os_clipboard_change_count() {
                        if last_seq == Some(cur_seq) {
                            continue;
                        }
                        last_seq = Some(cur_seq);
                    }

                    if cb.is_none() {
                        cb = Clipboard::new().ok();
                    }

                    let prev_hash = *last_observed.lock();
                    let Some(snapshot) = read_snapshot(cb.as_mut(), &opts, prev_hash) else {
                        continue;
                    };
                    let snap_hash = snapshot.hash();

                    if prev_hash == Some(snap_hash) {
                        continue;
                    }

                    // Check remote echo suppression window.
                    let is_suppressed = {
                        let guard = suppressed.lock();
                        match *guard {
                            Some((h, ts)) if h == snap_hash && ts.elapsed() < Duration::from_secs(5) => {
                                true
                            }
                            _ => false,
                        }
                    };
                    *last_observed.lock() = Some(snap_hash);

                    if is_suppressed {
                        tracing::trace!(target: "crosslink_count", clipboard_echo = 1u64);
                        debug!("Suppressed remote clipboard echo");
                        continue;
                    }

                    on_change(snapshot);
                }
            });
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
    }
}

impl Drop for ClipboardManager {
    fn drop(&mut self) {
        self.stop();
    }
}

fn hash_rgba(width: u32, height: u32, raw: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"rgba:");
    h.update(width.to_le_bytes());
    h.update(height.to_le_bytes());
    h.update(raw);
    h.finalize().into()
}

fn hash_file_paths(paths: &[PathBuf]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"files:");
    for p in paths {
        h.update(p.to_string_lossy().as_bytes());
        h.update(b"\0");
    }
    h.finalize().into()
}

/// Fast O(1) OS-native clipboard generation counter so idle polling does ZERO allocations
/// and ZERO PNG re-encoding when the clipboard has not changed.
fn os_clipboard_change_count() -> Option<u64> {
    #[cfg(windows)]
    {
        Some(win_clipboard::sequence_number())
    }
    #[cfg(target_os = "macos")]
    {
        mac_clipboard::change_count()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

fn read_snapshot(
    cb: Option<&mut Clipboard>,
    opts: &ClipboardOptions,
    last_hash: Option<[u8; 32]>,
) -> Option<LocalClipboardItem> {
    // 1. Check copied OS files first (Windows CF_HDROP).
    #[cfg(windows)]
    if opts.sync_files {
        if let Ok(paths) = win_clipboard::get_file_list() {
            if !paths.is_empty() {
                let hash = hash_file_paths(&paths);
                if last_hash == Some(hash) {
                    return None;
                }
                return Some(LocalClipboardItem::Files { paths, hash });
            }
        }
    }

    let cb = cb?;

    // 2. Check text clipboard (skip abnormally giant > 2 MB blobs to prevent OOM).
    if opts.sync_text {
        if let Ok(text) = cb.get_text() {
            if !text.is_empty() && text.len() <= 2 * 1024 * 1024 {
                let hash = sha256_bytes(text.as_bytes());
                if last_hash == Some(hash) {
                    return None;
                }
                return Some(LocalClipboardItem::Text { text, hash });
            }
        }
    }

    // 3. Check image clipboard: compute hash BEFORE expensive PNG encoding so duplicate
    //    screenshots never waste CPU or RAM!
    if opts.sync_image {
        if let Ok(img) = cb.get_image() {
            let width = img.width as u32;
            let height = img.height as u32;
            // Safety guard against huge raw bitmaps (> 64 MB uncompressed RGBA).
            let raw_len = img.bytes.len();
            if width > 0 && height > 0 && raw_len <= 64 * 1024 * 1024 {
                let raw_hash = hash_rgba(width, height, &img.bytes);
                if last_hash == Some(raw_hash) {
                    return None;
                }
                if let Some(rgba) =
                    ImageBuffer::<Rgba<u8>, _>::from_raw(width, height, img.bytes.into_owned())
                {
                    let mut png_bytes = Vec::new();
                    if rgba
                        .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
                        .is_ok()
                        && png_bytes.len() <= opts.max_image_bytes
                    {
                        return Some(LocalClipboardItem::ImagePng {
                            width,
                            height,
                            png_bytes,
                            hash: raw_hash,
                        });
                    }
                }
            }
        }
    }

    None
}

#[cfg(windows)]
mod win_clipboard {
    use super::ClipboardError;
    use std::ffi::OsString;
    use std::mem::size_of;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;
    use std::ptr::{copy_nonoverlapping, null_mut};
    use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, POINT};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GHND};
    use windows_sys::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};

    const CF_HDROP_FMT: u32 = 15;

    pub fn sequence_number() -> u64 {
        unsafe { GetClipboardSequenceNumber() as u64 }
    }

    pub fn get_file_list() -> Result<Vec<PathBuf>, ClipboardError> {
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP_FMT) == 0 {
                return Ok(Vec::new());
            }
            if OpenClipboard(null_mut()) == 0 {
                return Err(ClipboardError::Unavailable("OpenClipboard failed".into()));
            }
            let mut result = Vec::new();
            let handle: HANDLE = GetClipboardData(CF_HDROP_FMT);
            if !handle.is_null() {
                let hdrop = handle as HDROP;
                let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, null_mut(), 0);
                for idx in 0..count {
                    let len = DragQueryFileW(hdrop, idx, null_mut(), 0);
                    if len > 0 {
                        let mut buf = vec![0u16; (len + 1) as usize];
                        DragQueryFileW(hdrop, idx, buf.as_mut_ptr(), len + 1);
                        let os = OsString::from_wide(&buf[..len as usize]);
                        result.push(PathBuf::from(os));
                    }
                }
            }
            CloseClipboard();
            Ok(result)
        }
    }

    pub fn set_file_list(paths: &[PathBuf]) -> Result<(), ClipboardError> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut wide_chars: Vec<u16> = Vec::new();
        for p in paths {
            wide_chars.extend(p.as_os_str().encode_wide());
            wide_chars.push(0);
        }
        wide_chars.push(0); // double-null terminated

        let total_bytes = size_of::<DROPFILES>() + wide_chars.len() * size_of::<u16>();

        unsafe {
            let hglobal = GlobalAlloc(GHND, total_bytes);
            if hglobal.is_null() {
                return Err(ClipboardError::Unavailable("GlobalAlloc failed".into()));
            }
            let ptr = GlobalLock(hglobal) as *mut u8;
            if ptr.is_null() {
                GlobalFree(hglobal);
                return Err(ClipboardError::Unavailable("GlobalLock failed".into()));
            }

            let df = DROPFILES {
                pFiles: size_of::<DROPFILES>() as u32,
                pt: POINT { x: 0, y: 0 },
                fNC: 0,
                fWide: 1,
            };
            copy_nonoverlapping(&df as *const DROPFILES as *const u8, ptr, size_of::<DROPFILES>());
            copy_nonoverlapping(
                wide_chars.as_ptr() as *const u8,
                ptr.add(size_of::<DROPFILES>()),
                wide_chars.len() * size_of::<u16>(),
            );
            GlobalUnlock(hglobal);

            if OpenClipboard(null_mut()) == 0 {
                GlobalFree(hglobal);
                return Err(ClipboardError::Unavailable("OpenClipboard failed".into()));
            }
            EmptyClipboard();
            let ok = SetClipboardData(CF_HDROP_FMT, hglobal as HANDLE);
            CloseClipboard();
            if ok.is_null() {
                GlobalFree(hglobal);
                return Err(ClipboardError::Unavailable("SetClipboardData(CF_HDROP) failed".into()));
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
mod mac_clipboard {
    use super::ClipboardError;
    use std::ffi::{c_char, c_void};
    use std::path::PathBuf;
    use std::process::Command;

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
    }

    /// Zero-allocation O(1) macOS `[[NSPasteboard generalPasteboard] changeCount]`.
    pub fn change_count() -> Option<u64> {
        unsafe {
            let cls = objc_getClass(b"NSPasteboard\0".as_ptr() as *const c_char);
            if cls.is_null() {
                return None;
            }
            let sel_gen = sel_registerName(b"generalPasteboard\0".as_ptr() as *const c_char);
            let msg0_ptr: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let pb = msg0_ptr(cls, sel_gen);
            if pb.is_null() {
                return None;
            }
            let sel_cc = sel_registerName(b"changeCount\0".as_ptr() as *const c_char);
            let msg0_isize: unsafe extern "C" fn(*mut c_void, *mut c_void) -> isize =
                std::mem::transmute(objc_msgSend as *const ());
            let count = msg0_isize(pb, sel_cc);
            Some(count as u64)
        }
    }

    const SET_FILES_APPLESCRIPT: &str = r#"
use framework "AppKit"
use framework "Foundation"
on run argv
    set pb to current application's NSPasteboard's generalPasteboard()
    pb's clearContents()
    set urls to current application's NSMutableArray's array()
    repeat with p in argv
        set u to current application's NSURL's fileURLWithPath:p
        urls's addObject:u
    end repeat
    pb's writeObjects:urls
end run
"#;

    pub fn set_file_list(paths: &[PathBuf]) -> Result<(), ClipboardError> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut cmd = Command::new("osascript");
        cmd.arg("-e").arg(SET_FILES_APPLESCRIPT).arg("--");
        for p in paths {
            cmd.arg(p.as_os_str());
        }
        let status = cmd
            .status()
            .map_err(|e| ClipboardError::Unavailable(format!("osascript failed: {e}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(ClipboardError::Unavailable(
                "osascript NSPasteboard writeObjects exited non-zero".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_differ_for_different_content() {
        assert_ne!(sha256_bytes(b"abc"), sha256_bytes(b"abd"));
        assert_ne!(
            hash_file_paths(&[PathBuf::from("a.txt")]),
            hash_file_paths(&[PathBuf::from("b.txt")])
        );
    }
}
