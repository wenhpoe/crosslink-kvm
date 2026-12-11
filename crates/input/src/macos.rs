use crate::{
    edge_entry_coords, maybe_swap_key, CapturedEvent, GlobalHotkey, InputCaptureHandle, InputError,
    InputInjector, ModifierState, PlatformDiagnostics,
};
use crosslink_protocol::{
    Edge, HandoffKind, InputEvent, KeyCode, MonitorRect, MouseButton, OsKind, ScreenInfo,
};
use libc::c_void;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::ffi::CStr;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::debug;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

type CGEventRef = *mut c_void;
type CGEventTapProxy = *mut c_void;
type CFMachPortRef = *mut c_void;
type CFRunLoopSourceRef = *mut c_void;
type CFRunLoopRef = *mut c_void;
type CFStringRef = *const c_void;
type CFArrayRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFDataRef = *const c_void;
type CFURLRef = *const c_void;
type PasteboardRef = *mut c_void;
type PasteboardItemID = *mut c_void;

type CGEventTapCallBack = unsafe extern "C" fn(
    proxy: CGEventTapProxy,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef;

// CoreGraphics event type constants
const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
const K_CG_EVENT_KEY_DOWN: u32 = 10;
const K_CG_EVENT_KEY_UP: u32 = 11;
const K_CG_EVENT_FLAGS_CHANGED: u32 = 12;
const K_CG_EVENT_SCROLL_WHEEL: u32 = 22;
const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
const K_CG_EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;
const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFFFFFE;

// Event fields
const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
const K_CG_MOUSE_EVENT_BUTTON_NUMBER: u32 = 3;
const K_CG_MOUSE_EVENT_DELTA_X: u32 = 4;
const K_CG_MOUSE_EVENT_DELTA_Y: u32 = 5;
const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
const K_CG_SCROLL_WHEEL_DELTA_AXIS_1: u32 = 11;
const K_CG_SCROLL_WHEEL_DELTA_AXIS_2: u32 = 12;
const K_CG_EVENT_SOURCE_USER_DATA: u32 = 42;

// Modifier flags (CGEventFlags)
const K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT: u64 = 0x0001_0000;
const K_CG_EVENT_FLAG_MASK_SHIFT: u64 = 0x0002_0000;
const K_CG_EVENT_FLAG_MASK_CONTROL: u64 = 0x0004_0000;
const K_CG_EVENT_FLAG_MASK_ALTERNATE: u64 = 0x0008_0000;
const K_CG_EVENT_FLAG_MASK_COMMAND: u64 = 0x0010_0000;

const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
const K_CG_EVENT_TAP_OPTION_DEFAULT: u32 = 0;
const K_CG_SCROLL_EVENT_UNIT_PIXEL: u32 = 0;

// Window list & CoreFoundation constants
const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;
const K_PASTEBOARD_MODIFIED: u32 = 1 << 0;

const EDGE_BIT_LEFT: u8 = 1 << 0;
const EDGE_BIT_RIGHT: u8 = 1 << 1;
const EDGE_BIT_TOP: u8 = 1 << 2;
const EDGE_BIT_BOTTOM: u8 = 1 << 3;

const MAC_KEYCODE_ESCAPE: u16 = 53;
const CROSSLINK_INJECTED_TAG: i64 = 0x4352_4F53_534C_4B01;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGWindowLayer: CFStringRef;
    static kCGWindowBounds: CFStringRef;
    static kCGWindowAlpha: CFStringRef;
    static kCGWindowOwnerPID: CFStringRef;

    fn CGMainDisplayID() -> u32;
    fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut u32,
        display_count: *mut u32,
    ) -> i32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGAssociateMouseAndMouseCursorPosition(connected: bool) -> i32;
    fn CGWarpMouseCursorPosition(new_cursor_position: CGPoint) -> i32;
    fn CGDisplayHideCursor(display: u32) -> i32;
    fn CGDisplayShowCursor(display: u32) -> i32;
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: CGEventTapCallBack,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventGetFlags(event: CGEventRef) -> u64;
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventCreate(source: *const c_void) -> CGEventRef;
    fn CGEventCreateMouseEvent(
        source: *const c_void,
        mouse_type: u32,
        mouse_cursor_position: CGPoint,
        mouse_button: u32,
    ) -> CGEventRef;
    fn CGEventCreateKeyboardEvent(
        source: *const c_void,
        virtual_key: u16,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent2(
        source: *const c_void,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> CGEventRef;
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFArrayRef;
    fn CGRectMakeWithDictionaryRepresentation(dict: CFDictionaryRef, rect: *mut CGRect) -> bool;
}

#[repr(C)]
struct CFCallBacksOpaque {
    _private: [u8; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopCommonModes: CFStringRef;
    static kCFBooleanTrue: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: CFCallBacksOpaque;
    static kCFTypeDictionaryValueCallBacks: CFCallBacksOpaque;
    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFMachPortCreateRunLoopSource(
        allocator: *const c_void,
        port: CFMachPortRef,
        order: isize,
    ) -> CFRunLoopSourceRef;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRun();
    fn CFRunLoopStop(rl: CFRunLoopRef);
    fn CFRelease(cf: *const c_void);
    fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(number: *const c_void, the_type: isize, value_ptr: *mut c_void) -> bool;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: bool,
    ) -> CFStringRef;
    fn CFDataGetLength(data: CFDataRef) -> isize;
    fn CFDataGetBytePtr(data: CFDataRef) -> *const u8;
    fn CFURLCreateWithBytes(
        allocator: *const c_void,
        url_bytes: *const u8,
        length: isize,
        encoding: u32,
        base_url: CFURLRef,
    ) -> CFURLRef;
    fn CFURLCreateFilePathURL(
        allocator: *const c_void,
        url: CFURLRef,
        error: *mut *mut c_void,
    ) -> CFURLRef;
    fn CFURLGetFileSystemRepresentation(
        url: CFURLRef,
        resolve_against_base: bool,
        buffer: *mut u8,
        max_buf_len: isize,
    ) -> bool;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    static kAXTrustedCheckOptionPrompt: CFStringRef;
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    fn PasteboardCreate(in_name: CFStringRef, out_pasteboard: *mut PasteboardRef) -> i32;
    fn PasteboardSynchronize(in_pasteboard: PasteboardRef) -> u32;
    fn PasteboardGetItemCount(in_pasteboard: PasteboardRef, out_item_count: *mut usize) -> i32;
    fn PasteboardGetItemIdentifier(
        in_pasteboard: PasteboardRef,
        in_index: isize,
        out_item: *mut PasteboardItemID,
    ) -> i32;
    fn PasteboardCopyItemFlavorData(
        in_pasteboard: PasteboardRef,
        in_item: PasteboardItemID,
        in_flavor_type: CFStringRef,
        out_data: *mut CFDataRef,
    ) -> i32;
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

unsafe fn make_cf_string(s: &[u8]) -> CFStringRef {
    CFStringCreateWithBytes(
        null(),
        s.as_ptr(),
        s.len() as isize,
        K_CF_STRING_ENCODING_UTF8,
        false,
    )
}

/// Read file paths currently held in macOS's system drag pasteboard (`Apple CFPasteboard drag`).
unsafe fn read_drag_pasteboard_files(pb: PasteboardRef) -> Vec<PathBuf> {
    if pb.is_null() {
        return Vec::new();
    }
    let mut count: usize = 0;
    if PasteboardGetItemCount(pb, &mut count) != 0 || count == 0 {
        return Vec::new();
    }

    let flavor = make_cf_string(b"public.file-url");
    if flavor.is_null() {
        return Vec::new();
    }

    let mut paths = Vec::new();
    for idx in 1..=(count.min(256) as isize) {
        let mut item_id: PasteboardItemID = null_mut();
        if PasteboardGetItemIdentifier(pb, idx, &mut item_id) != 0 || item_id.is_null() {
            continue;
        }
        let mut data: CFDataRef = null();
        if PasteboardCopyItemFlavorData(pb, item_id, flavor, &mut data) != 0 || data.is_null() {
            continue;
        }
        let len = CFDataGetLength(data);
        let ptr = CFDataGetBytePtr(data);
        if len > 0 && !ptr.is_null() {
            let url = CFURLCreateWithBytes(null(), ptr, len, K_CF_STRING_ENCODING_UTF8, null());
            if !url.is_null() {
                // Resolve Finder's `file:///.file/id=...` reference URLs into real POSIX paths.
                let file_url = CFURLCreateFilePathURL(null(), url, null_mut());
                let target_url = if !file_url.is_null() { file_url } else { url };
                let mut buf = [0u8; 4096];
                if CFURLGetFileSystemRepresentation(
                    target_url,
                    true,
                    buf.as_mut_ptr(),
                    buf.len() as isize,
                ) {
                    if let Ok(cstr) = CStr::from_bytes_until_nul(&buf) {
                        if let Ok(path_str) = cstr.to_str() {
                            let p = PathBuf::from(path_str);
                            if p.exists() {
                                paths.push(p);
                            }
                        }
                    }
                }
                if !file_url.is_null() {
                    CFRelease(file_url);
                }
                CFRelease(url);
            }
        }
        CFRelease(data);
    }

    CFRelease(flavor);
    paths
}

pub fn get_screen_info() -> ScreenInfo {
    unsafe {
        let main_id = CGMainDisplayID();
        let mut displays = [0u32; 16];
        let mut count = 0u32;
        if CGGetActiveDisplayList(displays.len() as u32, displays.as_mut_ptr(), &mut count) != 0
            || count == 0
        {
            return ScreenInfo::default();
        }

        let mut monitors = Vec::new();
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;

        for &id in &displays[..count as usize] {
            let rect = CGDisplayBounds(id);
            let x = rect.origin.x.round() as i32;
            let y = rect.origin.y.round() as i32;
            let w = rect.size.width.round() as i32;
            let h = rect.size.height.round() as i32;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x + w);
            max_y = max_y.max(y + h);
            monitors.push(MonitorRect {
                x,
                y,
                width: w.max(1),
                height: h.max(1),
                scale_factor: 1.0,
                is_primary: id == main_id,
            });
        }

        ScreenInfo {
            virtual_x: min_x,
            virtual_y: min_y,
            virtual_width: (max_x - min_x).max(1),
            virtual_height: (max_y - min_y).max(1),
            monitors,
        }
    }
}

pub fn check_diagnostics() -> PlatformDiagnostics {
    let trusted = unsafe { AXIsProcessTrusted() };
    let mut warnings = Vec::new();
    if !trusted {
        warnings.push(
            "未授予 macOS 辅助功能权限：请在「系统设置 -> 隐私与安全性 -> 辅助功能」中允许 CrossLink。"
                .to_string(),
        );
    }
    PlatformDiagnostics {
        os: OsKind::MacOS,
        display_server: "Quartz / CoreGraphics".to_string(),
        capture_ready: trusted,
        inject_ready: trusted,
        warnings,
    }
}

/// Detect whether the cursor is directly over the macOS Desktop (not covered by any normal
/// layer-0 application window) using zero-permission CoreGraphics window list queries.
pub fn is_cursor_over_desktop() -> bool {
    unsafe {
        let cur = MacInjector::current_cursor_pos();
        let list = CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
            0,
        );
        if list.is_null() {
            return false;
        }
        let count = CFArrayGetCount(list);
        let mut covered = false;
        for i in 0..count {
            let dict = CFArrayGetValueAtIndex(list, i) as CFDictionaryRef;
            if dict.is_null() {
                continue;
            }
            let layer_val = CFDictionaryGetValue(dict, kCGWindowLayer);
            if layer_val.is_null() {
                continue;
            }
            let mut layer: i32 = -1;
            if !CFNumberGetValue(
                layer_val,
                K_CF_NUMBER_SINT32_TYPE,
                (&mut layer as *mut i32) as *mut c_void,
            ) || layer != 0
            {
                continue;
            }

            let alpha_val = CFDictionaryGetValue(dict, kCGWindowAlpha);
            if !alpha_val.is_null() {
                let mut alpha: f64 = 1.0;
                if CFNumberGetValue(
                    alpha_val,
                    K_CF_NUMBER_FLOAT64_TYPE,
                    (&mut alpha as *mut f64) as *mut c_void,
                ) && alpha <= 0.01
                {
                    continue;
                }
            }

            let bounds_dict = CFDictionaryGetValue(dict, kCGWindowBounds) as CFDictionaryRef;
            if bounds_dict.is_null() {
                continue;
            }
            let mut rect = CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize {
                    width: 0.0,
                    height: 0.0,
                },
            };
            if CGRectMakeWithDictionaryRepresentation(bounds_dict, &mut rect)
                && rect.size.width > 1.0
                && rect.size.height > 1.0
                && cur.x >= rect.origin.x
                && cur.x <= rect.origin.x + rect.size.width
                && cur.y >= rect.origin.y
                && cur.y <= rect.origin.y + rect.size.height
            {
                covered = true;
                break;
            }
        }
        CFRelease(list);
        !covered
    }
}

pub fn focus_window_under_cursor() {
    // On macOS, avoid synthetic clicks over arbitrary UI elements; the frontmost app
    // or Finder window receives Cmd+V directly while Desktop drops copy directly to ~/Desktop.
}

pub fn get_cursor_position() -> (i32, i32) {
    let p = MacInjector::current_cursor_pos();
    (p.x.round() as i32, p.y.round() as i32)
}

/// Detect whether any other app's layer-0 window covers the entire main display (fullscreen video/game).
pub fn is_foreground_fullscreen() -> bool {
    unsafe {
        let self_pid = std::process::id() as i32;
        let main_rect = CGDisplayBounds(CGMainDisplayID());
        let list = CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
            0,
        );
        if list.is_null() {
            return false;
        }
        let count = CFArrayGetCount(list);
        let mut fullscreen = false;
        for i in 0..count {
            let dict = CFArrayGetValueAtIndex(list, i) as CFDictionaryRef;
            if dict.is_null() {
                continue;
            }
            let pid_val = CFDictionaryGetValue(dict, kCGWindowOwnerPID);
            if !pid_val.is_null() {
                let mut pid: i32 = 0;
                if CFNumberGetValue(
                    pid_val,
                    K_CF_NUMBER_SINT32_TYPE,
                    (&mut pid as *mut i32) as *mut c_void,
                ) && pid == self_pid
                {
                    continue;
                }
            }
            let layer_val = CFDictionaryGetValue(dict, kCGWindowLayer);
            if layer_val.is_null() {
                continue;
            }
            let mut layer: i32 = -1;
            if !CFNumberGetValue(
                layer_val,
                K_CF_NUMBER_SINT32_TYPE,
                (&mut layer as *mut i32) as *mut c_void,
            ) || layer != 0
            {
                continue;
            }
            let bounds_dict = CFDictionaryGetValue(dict, kCGWindowBounds) as CFDictionaryRef;
            if bounds_dict.is_null() {
                continue;
            }
            let mut rect = CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize {
                    width: 0.0,
                    height: 0.0,
                },
            };
            if CGRectMakeWithDictionaryRepresentation(bounds_dict, &mut rect)
                && rect.size.width >= main_rect.size.width - 2.0
                && rect.size.height >= main_rect.size.height - 2.0
                && rect.origin.x <= main_rect.origin.x + 2.0
                && rect.origin.y <= main_rect.origin.y + 2.0
            {
                fullscreen = true;
                break;
            }
        }
        CFRelease(list);
        fullscreen
    }
}

/// Lock macOS immediately via the universal `Control + Command + Q` shortcut (fallback `pmset displaysleepnow`).
pub fn lock_workstation() -> Result<(), InputError> {
    const MAC_KEYCODE_Q: u16 = 12;
    let flags = K_CG_EVENT_FLAG_MASK_CONTROL | K_CG_EVENT_FLAG_MASK_COMMAND;
    unsafe {
        MacInjector::post_tagged_with_flags(
            CGEventCreateKeyboardEvent(null_mut(), MAC_KEYCODE_Q, true),
            flags,
        );
        MacInjector::post_tagged_with_flags(
            CGEventCreateKeyboardEvent(null_mut(), MAC_KEYCODE_Q, false),
            flags,
        );
    }
    let _ = std::process::Command::new("pmset")
        .arg("displaysleepnow")
        .spawn();
    Ok(())
}

/// Query active browser tab URL on macOS via AppleScript (Safari, Chrome, Arc, Edge, Brave).
pub fn capture_active_browser_url() -> Option<(HandoffKind, String)> {
    const SCRIPT: &str = r#"
tell application "System Events"
    set frontApp to name of first application process whose frontmost is true
end tell
if frontApp is "Safari" then
    tell application "Safari" to return URL of front document
else if frontApp is "Google Chrome" then
    tell application "Google Chrome" to return URL of active tab of front window
else if frontApp is "Arc" then
    tell application "Arc" to return URL of active tab of front window
else if frontApp is "Microsoft Edge" then
    tell application "Microsoft Edge" to return URL of active tab of front window
else if frontApp is "Brave Browser" then
    tell application "Brave Browser" to return URL of active tab of front window
end if
return ""
"#;
    let out = std::process::Command::new("osascript")
        .arg("-e")
        .arg(SCRIPT)
        .output()
        .ok()?;
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if url.starts_with("https://") || url.starts_with("http://") {
        Some((HandoffKind::Url, url))
    } else {
        None
    }
}

pub fn open_url_in_default_browser(url: &str) -> Result<(), InputError> {
    std::process::Command::new("open")
        .arg(url)
        .spawn()
        .map_err(|e| InputError::InjectFailed(format!("open URL failed: {e}")))?;
    Ok(())
}

/// Resolve the `.app` bundle path containing the current macOS executable (e.g. `/Applications/CrossLink KVM.app`).
fn current_app_bundle_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    for ancestor in exe.ancestors() {
        if ancestor.extension().and_then(|s| s.to_str()) == Some("app") {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

/// Trigger macOS's native Accessibility prompt dialog (`AXIsProcessTrustedWithOptions`),
/// which automatically registers the running `.app` into System Settings -> Accessibility.
pub fn prompt_accessibility_permission() -> bool {
    unsafe {
        let key: *const c_void = kAXTrustedCheckOptionPrompt;
        let val: *const c_void = kCFBooleanTrue;
        let dict = CFDictionaryCreate(
            null(),
            &key,
            &val,
            1,
            &kCFTypeDictionaryKeyCallBacks as *const CFCallBacksOpaque as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const CFCallBacksOpaque as *const c_void,
        );
        if dict.is_null() {
            return AXIsProcessTrusted();
        }
        let trusted = AXIsProcessTrustedWithOptions(dict);
        CFRelease(dict);
        trusted
    }
}

/// Open macOS System Settings directly to Privacy & Security -> Accessibility.
pub fn open_accessibility_settings() {
    let _ = prompt_accessibility_permission();
    let _ = std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        .spawn();
}

/// One-click & auto-heal macOS Accessibility repair:
/// 1. Verifies the `.app` bundle signature; if missing or bare `linker-signed`, runs `codesign --force --deep --sign -`.
/// 2. Clears any quarantine extended attributes (`xattr -cr`).
/// 3. Resets stale old-version TCC entries (`tccutil reset Accessibility dev.crosslink.kvm`).
/// 4. Prompts native macOS Accessibility dialog & opens System Settings -> Accessibility.
pub fn repair_accessibility_permissions(force_resign: bool) -> Result<String, InputError> {
    use std::process::Command;

    let mut steps = Vec::new();
    let bundle_path = current_app_bundle_path()
        .unwrap_or_else(|| PathBuf::from("/Applications/CrossLink KVM.app"));

    if bundle_path.exists() {
        let needs_sign = force_resign || {
            let check = Command::new("/usr/bin/codesign")
                .args(["-dv"])
                .arg(&bundle_path)
                .output();
            match check {
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    !out.status.success()
                        || stderr.contains("linker-signed")
                        || !stderr.contains("Identifier=dev.crosslink.kvm")
                }
                Err(_) => false,
            }
        };

        if needs_sign {
            if let Ok(out) = Command::new("/usr/bin/codesign")
                .args(["--force", "--deep", "--sign", "-"])
                .arg(&bundle_path)
                .output()
            {
                if out.status.success() {
                    steps.push("已自动整包封签 (.app)");
                }
            }
        }

        if let Ok(out) = Command::new("/usr/bin/xattr")
            .arg("-cr")
            .arg(&bundle_path)
            .output()
        {
            if out.status.success() {
                steps.push("已清除隔离属性");
            }
        }
    }

    if let Ok(out) = Command::new("/usr/bin/tccutil")
        .args(["reset", "Accessibility", "dev.crosslink.kvm"])
        .output()
    {
        if out.status.success() {
            steps.push("已重置旧版 TCC 权限缓存");
        }
    }

    let already_trusted = prompt_accessibility_permission();
    if !already_trusted {
        let _ = Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .spawn();
    }

    if already_trusted {
        Ok("macOS 辅助功能权限已就绪！".to_string())
    } else if steps.is_empty() {
        Ok("已唤起 macOS 辅助功能授权窗口，请打开 CrossLink KVM 开关（如未生效请点击「重启应用」）。".to_string())
    } else {
        Ok(format!(
            "{}；请在打开的「辅助功能」窗口中勾选 CrossLink KVM（若开关打开后仍提示，点「重启应用」即可生效）。",
            steps.join(" · ")
        ))
    }
}

struct MacCaptureState {
    captured: AtomicBool,
    anchor_x: AtomicI32,
    anchor_y: AtomicI32,
    ctrl_down: AtomicBool,
    alt_down: AtomicBool,
    shift_down: AtomicBool,
    connected_edges_mask: AtomicU8,
    remote_file_dragging: AtomicBool,
    last_drag_trigger_ms: AtomicU64,
    vx: AtomicI32,
    vy: AtomicI32,
    vw: AtomicI32,
    vh: AtomicI32,
    drag_pb: AtomicPtr<c_void>,
    tap_port: AtomicPtr<c_void>,
    run_loop: AtomicPtr<c_void>,
    tx: SyncSender<CapturedEvent>,
}

fn refresh_mac_capture_bounds(state: &MacCaptureState) {
    let s = get_screen_info();
    state.vx.store(s.virtual_x, Ordering::Relaxed);
    state.vy.store(s.virtual_y, Ordering::Relaxed);
    state.vw.store(s.virtual_width.max(1), Ordering::Relaxed);
    state.vh.store(s.virtual_height.max(1), Ordering::Relaxed);
}

fn detect_mac_connected_edge(state: &MacCaptureState, x: i32, y: i32, margin: i32) -> Option<(Edge, f32)> {
    let mask = state.connected_edges_mask.load(Ordering::Relaxed);
    if mask == 0 {
        return None;
    }
    let vx = state.vx.load(Ordering::Relaxed);
    let vy = state.vy.load(Ordering::Relaxed);
    let vw = state.vw.load(Ordering::Relaxed).max(1);
    let vh = state.vh.load(Ordering::Relaxed).max(1);
    let max_x = vx + vw - 1;
    let max_y = vy + vh - 1;

    if (mask & EDGE_BIT_LEFT) != 0 && x <= vx + margin {
        return Some((Edge::Left, ((y - vy) as f32 / vh as f32).clamp(0.02, 0.98)));
    }
    if (mask & EDGE_BIT_RIGHT) != 0 && x >= max_x - margin {
        return Some((Edge::Right, ((y - vy) as f32 / vh as f32).clamp(0.02, 0.98)));
    }
    if (mask & EDGE_BIT_TOP) != 0 && y <= vy + margin {
        return Some((Edge::Top, ((x - vx) as f32 / vw as f32).clamp(0.02, 0.98)));
    }
    if (mask & EDGE_BIT_BOTTOM) != 0 && y >= max_y - margin {
        return Some((Edge::Bottom, ((x - vx) as f32 / vw as f32).clamp(0.02, 0.98)));
    }
    None
}

unsafe extern "C" fn event_tap_callback(
    _proxy: CGEventTapProxy,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef {
    let state = &*(user_info as *const MacCaptureState);

    if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT {
        let port = state.tap_port.load(Ordering::Acquire);
        if !port.is_null() {
            CGEventTapEnable(port, true);
        }
        return event;
    }

    if CGEventGetIntegerValueField(event, K_CG_EVENT_SOURCE_USER_DATA) == CROSSLINK_INJECTED_TAG {
        return event;
    }

    let captured = state.captured.load(Ordering::Acquire);

    if !captured {
        match event_type {
            K_CG_EVENT_LEFT_MOUSE_DOWN => {
                // Baseline sync so we can detect if THIS drag modifies the system drag pasteboard.
                let pb = state.drag_pb.load(Ordering::Acquire);
                if !pb.is_null() {
                    let _ = PasteboardSynchronize(pb);
                }
            }
            K_CG_EVENT_LEFT_MOUSE_DRAGGED => {
                let loc = CGEventGetLocation(event);
                let lx = loc.x.round() as i32;
                let ly = loc.y.round() as i32;
                if let Some((edge, normalized_pos)) = detect_mac_connected_edge(state, lx, ly, 3) {
                    let pb = state.drag_pb.load(Ordering::Acquire);
                    if !pb.is_null() {
                        let sync_flags = PasteboardSynchronize(pb);
                        if (sync_flags & K_PASTEBOARD_MODIFIED) != 0 {
                            let paths = read_drag_pasteboard_files(pb);
                            if !paths.is_empty() {
                                let now = now_ms();
                                let prev = state.last_drag_trigger_ms.swap(now, Ordering::AcqRel);
                                if now.saturating_sub(prev) >= 350 {
                                    debug!(
                                        "macOS Host caught cross-screen file drag on {:?} ({} item(s))",
                                        edge,
                                        paths.len()
                                    );
                                    state.remote_file_dragging.store(true, Ordering::Release);
                                    // Cancel local Finder drag animation while keeping physical LButton held.
                                    MacInjector::post_tagged(CGEventCreateKeyboardEvent(
                                        null_mut(),
                                        MAC_KEYCODE_ESCAPE,
                                        true,
                                    ));
                                    MacInjector::post_tagged(CGEventCreateKeyboardEvent(
                                        null_mut(),
                                        MAC_KEYCODE_ESCAPE,
                                        false,
                                    ));
                                    let _ = state.tx.try_send(CapturedEvent::EdgeFileDragStart {
                                        edge,
                                        normalized_pos,
                                        paths,
                                    });
                                    return null_mut();
                                }
                            }
                        }
                    }
                }
                // Do not emit normal LocalMouseMove while left button is dragging so window drags
                // to screen edges never accidentally jump across machines.
            }
            K_CG_EVENT_MOUSE_MOVED | K_CG_EVENT_RIGHT_MOUSE_DRAGGED => {
                let loc = CGEventGetLocation(event);
                let _ = state.tx.try_send(CapturedEvent::LocalMouseMove {
                    x: loc.x.round() as i32,
                    y: loc.y.round() as i32,
                });
            }
            K_CG_EVENT_KEY_DOWN => {
                let vk = CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) as u16;
                let code = KeyCode::from_macos_keycode(vk);
                let flags = CGEventGetFlags(event);
                let ctrl = (flags & K_CG_EVENT_FLAG_MASK_CONTROL) != 0;
                let alt = (flags & K_CG_EVENT_FLAG_MASK_ALTERNATE) != 0;
                if ctrl && alt {
                    match code {
                        KeyCode::KeyV => {
                            let _ = state.tx.try_send(CapturedEvent::HotkeyTriggered(
                                GlobalHotkey::OpenClipboardVault,
                            ));
                            return null_mut();
                        }
                        KeyCode::KeyB => {
                            let _ = state
                                .tx
                                .try_send(CapturedEvent::HotkeyTriggered(GlobalHotkey::HandoffBeam));
                            return null_mut();
                        }
                        KeyCode::KeyF => {
                            let _ = state.tx.try_send(CapturedEvent::HotkeyTriggered(
                                GlobalHotkey::FindCursorSonar,
                            ));
                            return null_mut();
                        }
                        KeyCode::KeyL => {
                            let _ = state
                                .tx
                                .try_send(CapturedEvent::HotkeyTriggered(GlobalHotkey::SyncLockAll));
                            return null_mut();
                        }
                        _ => {}
                    }
                }
            }
            K_CG_EVENT_FLAGS_CHANGED => {
                let flags = CGEventGetFlags(event);
                state
                    .ctrl_down
                    .store((flags & K_CG_EVENT_FLAG_MASK_CONTROL) != 0, Ordering::Relaxed);
                state.alt_down.store(
                    (flags & K_CG_EVENT_FLAG_MASK_ALTERNATE) != 0,
                    Ordering::Relaxed,
                );
                state
                    .shift_down
                    .store((flags & K_CG_EVENT_FLAG_MASK_SHIFT) != 0, Ordering::Relaxed);
            }
            _ => {}
        }
        return event;
    }

    match event_type {
        K_CG_EVENT_MOUSE_MOVED
        | K_CG_EVENT_LEFT_MOUSE_DRAGGED
        | K_CG_EVENT_RIGHT_MOUSE_DRAGGED
        | K_CG_EVENT_OTHER_MOUSE_DRAGGED => {
            let dx = CGEventGetIntegerValueField(event, K_CG_MOUSE_EVENT_DELTA_X) as i32;
            let dy = CGEventGetIntegerValueField(event, K_CG_MOUSE_EVENT_DELTA_Y) as i32;
            if dx != 0 || dy != 0 {
                let _ = state
                    .tx
                    .try_send(CapturedEvent::RemoteInput(InputEvent::MouseMoveRel { dx, dy }));
            }
            null_mut()
        }
        K_CG_EVENT_LEFT_MOUSE_DOWN => {
            let _ = state
                .tx
                .try_send(CapturedEvent::RemoteInput(InputEvent::MouseButton {
                    button: MouseButton::Left,
                    pressed: true,
                }));
            null_mut()
        }
        K_CG_EVENT_LEFT_MOUSE_UP => {
            if state.remote_file_dragging.swap(false, Ordering::AcqRel) {
                let _ = state.tx.try_send(CapturedEvent::EdgeFileDragDrop);
                return null_mut();
            }
            let _ = state
                .tx
                .try_send(CapturedEvent::RemoteInput(InputEvent::MouseButton {
                    button: MouseButton::Left,
                    pressed: false,
                }));
            null_mut()
        }
        K_CG_EVENT_RIGHT_MOUSE_DOWN | K_CG_EVENT_RIGHT_MOUSE_UP => {
            let _ = state
                .tx
                .try_send(CapturedEvent::RemoteInput(InputEvent::MouseButton {
                    button: MouseButton::Right,
                    pressed: event_type == K_CG_EVENT_RIGHT_MOUSE_DOWN,
                }));
            null_mut()
        }
        K_CG_EVENT_OTHER_MOUSE_DOWN | K_CG_EVENT_OTHER_MOUSE_UP => {
            let btn_num = CGEventGetIntegerValueField(event, K_CG_MOUSE_EVENT_BUTTON_NUMBER);
            let button = match btn_num {
                2 => Some(MouseButton::Middle),
                3 => Some(MouseButton::Back),
                4 => Some(MouseButton::Forward),
                _ => None,
            };
            if let Some(button) = button {
                let _ = state
                    .tx
                    .try_send(CapturedEvent::RemoteInput(InputEvent::MouseButton {
                        button,
                        pressed: event_type == K_CG_EVENT_OTHER_MOUSE_DOWN,
                    }));
            }
            null_mut()
        }
        K_CG_EVENT_SCROLL_WHEEL => {
            let dy = CGEventGetIntegerValueField(event, K_CG_SCROLL_WHEEL_DELTA_AXIS_1) as i32 * 40;
            let dx = CGEventGetIntegerValueField(event, K_CG_SCROLL_WHEEL_DELTA_AXIS_2) as i32 * 40;
            let _ = state
                .tx
                .try_send(CapturedEvent::RemoteInput(InputEvent::MouseWheel { dx, dy }));
            null_mut()
        }
        K_CG_EVENT_KEY_DOWN | K_CG_EVENT_KEY_UP => {
            let vk = CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) as u16;
            let code = KeyCode::from_macos_keycode(vk);
            let pressed = event_type == K_CG_EVENT_KEY_DOWN;

            match code {
                KeyCode::ControlLeft | KeyCode::ControlRight => {
                    state.ctrl_down.store(pressed, Ordering::Relaxed);
                }
                KeyCode::AltLeft | KeyCode::AltRight => {
                    state.alt_down.store(pressed, Ordering::Relaxed);
                }
                _ => {}
            }

            if pressed
                && state.ctrl_down.load(Ordering::Relaxed)
                && state.alt_down.load(Ordering::Relaxed)
            {
                match code {
                    KeyCode::Escape => {
                        state.captured.store(false, Ordering::Release);
                        state.remote_file_dragging.store(false, Ordering::Release);
                        CGAssociateMouseAndMouseCursorPosition(true);
                        CGDisplayShowCursor(CGMainDisplayID());
                        let _ = state.tx.try_send(CapturedEvent::EmergencyRelease);
                        return null_mut();
                    }
                    KeyCode::KeyV => {
                        let _ = state.tx.try_send(CapturedEvent::HotkeyTriggered(
                            GlobalHotkey::OpenClipboardVault,
                        ));
                        return null_mut();
                    }
                    KeyCode::KeyB => {
                        let _ = state
                            .tx
                            .try_send(CapturedEvent::HotkeyTriggered(GlobalHotkey::HandoffBeam));
                        return null_mut();
                    }
                    KeyCode::KeyF => {
                        let _ = state.tx.try_send(CapturedEvent::HotkeyTriggered(
                            GlobalHotkey::FindCursorSonar,
                        ));
                        return null_mut();
                    }
                    KeyCode::KeyL => {
                        let _ = state
                            .tx
                            .try_send(CapturedEvent::HotkeyTriggered(GlobalHotkey::SyncLockAll));
                        return null_mut();
                    }
                    _ => {}
                }
            }

            let _ = state
                .tx
                .try_send(CapturedEvent::RemoteInput(InputEvent::Key { code, pressed }));
            null_mut()
        }
        K_CG_EVENT_FLAGS_CHANGED => {
            let flags = CGEventGetFlags(event);
            let vk = CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) as u16;
            let code = KeyCode::from_macos_keycode(vk);

            let pressed = match code {
                KeyCode::ShiftLeft | KeyCode::ShiftRight => {
                    let down = (flags & K_CG_EVENT_FLAG_MASK_SHIFT) != 0;
                    state.shift_down.store(down, Ordering::Relaxed);
                    down
                }
                KeyCode::ControlLeft | KeyCode::ControlRight => {
                    let down = (flags & K_CG_EVENT_FLAG_MASK_CONTROL) != 0;
                    state.ctrl_down.store(down, Ordering::Relaxed);
                    down
                }
                KeyCode::AltLeft | KeyCode::AltRight => {
                    let down = (flags & K_CG_EVENT_FLAG_MASK_ALTERNATE) != 0;
                    state.alt_down.store(down, Ordering::Relaxed);
                    down
                }
                KeyCode::MetaLeft | KeyCode::MetaRight => {
                    (flags & K_CG_EVENT_FLAG_MASK_COMMAND) != 0
                }
                KeyCode::CapsLock => (flags & K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT) != 0,
                _ => return null_mut(),
            };

            let _ = state
                .tx
                .try_send(CapturedEvent::RemoteInput(InputEvent::Key { code, pressed }));
            null_mut()
        }
        _ => event,
    }
}

struct MacCaptureHandle {
    state: Arc<MacCaptureState>,
}

impl InputCaptureHandle for MacCaptureHandle {
    fn enter_remote_mode(&self, anchor_x: i32, anchor_y: i32) {
        self.state.anchor_x.store(anchor_x, Ordering::Relaxed);
        self.state.anchor_y.store(anchor_y, Ordering::Relaxed);
        let was_captured = self.state.captured.swap(true, Ordering::AcqRel);
        unsafe {
            CGWarpMouseCursorPosition(CGPoint {
                x: anchor_x as f64,
                y: anchor_y as f64,
            });
            CGAssociateMouseAndMouseCursorPosition(false);
            if !was_captured {
                CGDisplayHideCursor(CGMainDisplayID());
            }
        }
    }

    fn exit_remote_mode(&self, return_x: i32, return_y: i32) {
        self.state.captured.store(false, Ordering::Release);
        self.state
            .remote_file_dragging
            .store(false, Ordering::Release);
        unsafe {
            CGAssociateMouseAndMouseCursorPosition(true);
            CGWarpMouseCursorPosition(CGPoint {
                x: return_x as f64,
                y: return_y as f64,
            });
            CGDisplayShowCursor(CGMainDisplayID());
        }
    }

    fn is_remote_captured(&self) -> bool {
        self.state.captured.load(Ordering::Acquire)
    }

    fn set_connected_edges(&self, edges: [bool; 4]) {
        let mut mask = 0u8;
        if edges[0] {
            mask |= EDGE_BIT_LEFT;
        }
        if edges[1] {
            mask |= EDGE_BIT_RIGHT;
        }
        if edges[2] {
            mask |= EDGE_BIT_TOP;
        }
        if edges[3] {
            mask |= EDGE_BIT_BOTTOM;
        }
        self.state
            .connected_edges_mask
            .store(mask, Ordering::Relaxed);
        refresh_mac_capture_bounds(&self.state);
    }

    fn set_remote_file_dragging(&self, active: bool) {
        self.state
            .remote_file_dragging
            .store(active, Ordering::Release);
    }

    fn active_modifiers(&self) -> ModifierState {
        ModifierState {
            ctrl: self.state.ctrl_down.load(Ordering::Relaxed),
            alt: self.state.alt_down.load(Ordering::Relaxed),
            shift: self.state.shift_down.load(Ordering::Relaxed),
        }
    }

    fn stop(&self) {
        self.state.captured.store(false, Ordering::Release);
        self.state
            .remote_file_dragging
            .store(false, Ordering::Release);
        unsafe {
            CGAssociateMouseAndMouseCursorPosition(true);
            CGDisplayShowCursor(CGMainDisplayID());
            let rl = self.state.run_loop.swap(null_mut(), Ordering::AcqRel);
            if !rl.is_null() {
                CFRunLoopStop(rl);
            }
        }
    }
}

impl Drop for MacCaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn start_capture() -> Result<(Box<dyn InputCaptureHandle>, Receiver<CapturedEvent>), InputError> {
    if !unsafe { AXIsProcessTrusted() } {
        return Err(InputError::PermissionDenied(
            "macOS Accessibility permission is required to capture input".to_string(),
        ));
    }

    let s = get_screen_info();
    let (tx, rx) = mpsc::sync_channel(4096);
    let state = Arc::new(MacCaptureState {
        captured: AtomicBool::new(false),
        anchor_x: AtomicI32::new(500),
        anchor_y: AtomicI32::new(500),
        ctrl_down: AtomicBool::new(false),
        alt_down: AtomicBool::new(false),
        shift_down: AtomicBool::new(false),
        connected_edges_mask: AtomicU8::new(0),
        remote_file_dragging: AtomicBool::new(false),
        last_drag_trigger_ms: AtomicU64::new(0),
        vx: AtomicI32::new(s.virtual_x),
        vy: AtomicI32::new(s.virtual_y),
        vw: AtomicI32::new(s.virtual_width.max(1)),
        vh: AtomicI32::new(s.virtual_height.max(1)),
        drag_pb: AtomicPtr::new(null_mut()),
        tap_port: AtomicPtr::new(null_mut()),
        run_loop: AtomicPtr::new(null_mut()),
        tx,
    });

    let state_thread = state.clone();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();

    thread::Builder::new()
        .name("crosslink-macos-eventtap".to_string())
        .spawn(move || unsafe {
            // Attach to macOS system drag pasteboard for zero-overhead cross-screen file drag.
            let pb_name = make_cf_string(b"Apple CFPasteboard drag");
            let mut pb: PasteboardRef = null_mut();
            if !pb_name.is_null() {
                if PasteboardCreate(pb_name, &mut pb) == 0 && !pb.is_null() {
                    let _ = PasteboardSynchronize(pb);
                    state_thread.drag_pb.store(pb, Ordering::Release);
                }
                CFRelease(pb_name);
            }

            let mask: u64 = (1 << K_CG_EVENT_LEFT_MOUSE_DOWN)
                | (1 << K_CG_EVENT_LEFT_MOUSE_UP)
                | (1 << K_CG_EVENT_RIGHT_MOUSE_DOWN)
                | (1 << K_CG_EVENT_RIGHT_MOUSE_UP)
                | (1 << K_CG_EVENT_MOUSE_MOVED)
                | (1 << K_CG_EVENT_LEFT_MOUSE_DRAGGED)
                | (1 << K_CG_EVENT_RIGHT_MOUSE_DRAGGED)
                | (1 << K_CG_EVENT_KEY_DOWN)
                | (1 << K_CG_EVENT_KEY_UP)
                | (1 << K_CG_EVENT_FLAGS_CHANGED)
                | (1 << K_CG_EVENT_SCROLL_WHEEL)
                | (1 << K_CG_EVENT_OTHER_MOUSE_DOWN)
                | (1 << K_CG_EVENT_OTHER_MOUSE_UP)
                | (1 << K_CG_EVENT_OTHER_MOUSE_DRAGGED);

            let user_info = Arc::as_ptr(&state_thread) as *mut c_void;
            let tap = CGEventTapCreate(
                K_CG_HID_EVENT_TAP,
                K_CG_HEAD_INSERT_EVENT_TAP,
                K_CG_EVENT_TAP_OPTION_DEFAULT,
                mask,
                event_tap_callback,
                user_info,
            );
            if tap.is_null() {
                let pb_ptr = state_thread.drag_pb.swap(null_mut(), Ordering::AcqRel);
                if !pb_ptr.is_null() {
                    CFRelease(pb_ptr);
                }
                let _ = ready_tx.send(Err("CGEventTapCreate returned null".to_string()));
                return;
            }
            state_thread.tap_port.store(tap, Ordering::Release);
            let source = CFMachPortCreateRunLoopSource(null_mut(), tap, 0);
            let rl = CFRunLoopGetCurrent();
            state_thread.run_loop.store(rl, Ordering::Release);
            CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
            CGEventTapEnable(tap, true);

            debug!("macOS CGEventTap & drag pasteboard monitor active");
            let _ = ready_tx.send(Ok(()));

            CFRunLoopRun();

            CGEventTapEnable(tap, false);
            CFRelease(source);
            CFRelease(tap);
            let pb_ptr = state_thread.drag_pb.swap(null_mut(), Ordering::AcqRel);
            if !pb_ptr.is_null() {
                CFRelease(pb_ptr);
            }
        })
        .map_err(|e| InputError::CaptureInit(e.to_string()))?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok((Box::new(MacCaptureHandle { state }), rx)),
        Ok(Err(e)) => Err(InputError::CaptureInit(e)),
        Err(e) => Err(InputError::CaptureInit(e.to_string())),
    }
}

struct ClickTracker {
    last_time: Option<Instant>,
    last_pos: CGPoint,
    last_button: Option<MouseButton>,
    click_count: i64,
}

struct CachedMacScreen {
    info: ScreenInfo,
    updated_at: Instant,
}

struct CachedMacCursor {
    pos: CGPoint,
    updated_at: Instant,
}

struct MacInjector {
    pressed_keys: Mutex<HashSet<KeyCode>>,
    pressed_buttons: Mutex<HashSet<MouseButton>>,
    click_tracker: Mutex<ClickTracker>,
    cached_screen: Mutex<CachedMacScreen>,
    cached_cursor: Mutex<CachedMacCursor>,
}

impl MacInjector {
    fn current_cursor_pos() -> CGPoint {
        unsafe {
            let ev = CGEventCreate(null_mut());
            if ev.is_null() {
                return CGPoint { x: 0.0, y: 0.0 };
            }
            let loc = CGEventGetLocation(ev);
            CFRelease(ev);
            loc
        }
    }

    /// Zero-IPC screen bounds lookup on the 1000Hz mouse hot path (refreshed every 2s).
    fn cached_screen_bounds(&self) -> (f64, f64, f64, f64) {
        let mut guard = self.cached_screen.lock();
        if guard.updated_at.elapsed() >= Duration::from_secs(2) {
            guard.info = get_screen_info();
            guard.updated_at = Instant::now();
        }
        let min_x = guard.info.virtual_x as f64;
        let min_y = guard.info.virtual_y as f64;
        let max_x = (guard.info.virtual_x + guard.info.virtual_width - 1) as f64;
        let max_y = (guard.info.virtual_y + guard.info.virtual_height - 1) as f64;
        (min_x, min_y, max_x, max_y)
    }

    fn refresh_screen_info(&self) -> ScreenInfo {
        let info = get_screen_info();
        let mut guard = self.cached_screen.lock();
        guard.info = info.clone();
        guard.updated_at = Instant::now();
        info
    }

    /// Advance cursor position in memory with zero WindowServer IPC during active motion;
    /// re-sync from OS only if idle for >150ms (e.g. local trackpad took over).
    fn advance_cursor(&self, dx: i32, dy: i32) -> CGPoint {
        let (min_x, min_y, max_x, max_y) = self.cached_screen_bounds();
        let mut guard = self.cached_cursor.lock();
        let base = if guard.updated_at.elapsed() < Duration::from_millis(150) {
            guard.pos
        } else {
            Self::current_cursor_pos()
        };
        let next = CGPoint {
            x: (base.x + dx as f64).clamp(min_x, max_x),
            y: (base.y + dy as f64).clamp(min_y, max_y),
        };
        guard.pos = next;
        guard.updated_at = Instant::now();
        next
    }

    fn current_or_cached_cursor(&self) -> CGPoint {
        let mut guard = self.cached_cursor.lock();
        if guard.updated_at.elapsed() < Duration::from_millis(150) {
            guard.pos
        } else {
            let live = Self::current_cursor_pos();
            guard.pos = live;
            guard.updated_at = Instant::now();
            live
        }
    }

    fn set_cached_cursor(&self, pos: CGPoint) {
        let mut guard = self.cached_cursor.lock();
        guard.pos = pos;
        guard.updated_at = Instant::now();
    }

    fn active_modifier_flags(&self) -> u64 {
        let keys = self.pressed_keys.lock();
        let mut flags = 0u64;
        if keys.contains(&KeyCode::ShiftLeft) || keys.contains(&KeyCode::ShiftRight) {
            flags |= K_CG_EVENT_FLAG_MASK_SHIFT;
        }
        if keys.contains(&KeyCode::ControlLeft) || keys.contains(&KeyCode::ControlRight) {
            flags |= K_CG_EVENT_FLAG_MASK_CONTROL;
        }
        if keys.contains(&KeyCode::AltLeft) || keys.contains(&KeyCode::AltRight) {
            flags |= K_CG_EVENT_FLAG_MASK_ALTERNATE;
        }
        if keys.contains(&KeyCode::MetaLeft) || keys.contains(&KeyCode::MetaRight) {
            flags |= K_CG_EVENT_FLAG_MASK_COMMAND;
        }
        if keys.contains(&KeyCode::CapsLock) {
            flags |= K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT;
        }
        flags
    }

    fn post_tagged(ev: CGEventRef) {
        if !ev.is_null() {
            unsafe {
                CGEventSetIntegerValueField(ev, K_CG_EVENT_SOURCE_USER_DATA, CROSSLINK_INJECTED_TAG);
                CGEventPost(K_CG_HID_EVENT_TAP, ev);
                CFRelease(ev);
            }
        }
    }

    fn post_tagged_with_flags(ev: CGEventRef, flags: u64) {
        if !ev.is_null() {
            unsafe {
                CGEventSetFlags(ev, flags);
                CGEventSetIntegerValueField(ev, K_CG_EVENT_SOURCE_USER_DATA, CROSSLINK_INJECTED_TAG);
                CGEventPost(K_CG_HID_EVENT_TAP, ev);
                CFRelease(ev);
            }
        }
    }
}

impl InputInjector for MacInjector {
    fn inject(&self, event: InputEvent, swap_ctrl_meta: bool) -> Result<(), InputError> {
        match event {
            InputEvent::MouseMoveRel { dx, dy } => {
                let pos = self.advance_cursor(dx, dy);
                let (ev_type, btn_num) = {
                    let btns = self.pressed_buttons.lock();
                    if btns.contains(&MouseButton::Left) {
                        (K_CG_EVENT_LEFT_MOUSE_DRAGGED, 0)
                    } else if btns.contains(&MouseButton::Right) {
                        (K_CG_EVENT_RIGHT_MOUSE_DRAGGED, 1)
                    } else if btns.contains(&MouseButton::Middle) {
                        (K_CG_EVENT_OTHER_MOUSE_DRAGGED, 2)
                    } else {
                        (K_CG_EVENT_MOUSE_MOVED, 0)
                    }
                };
                let flags = self.active_modifier_flags();
                unsafe {
                    Self::post_tagged_with_flags(
                        CGEventCreateMouseEvent(null_mut(), ev_type, pos, btn_num),
                        flags,
                    );
                }
                Ok(())
            }
            InputEvent::MouseMoveAbs { norm_x, norm_y } => {
                let (min_x, min_y, max_x, max_y) = self.cached_screen_bounds();
                let pos = CGPoint {
                    x: min_x + (norm_x.clamp(0.0, 1.0) as f64 * (max_x - min_x + 1.0)),
                    y: min_y + (norm_y.clamp(0.0, 1.0) as f64 * (max_y - min_y + 1.0)),
                };
                self.set_cached_cursor(pos);
                let flags = self.active_modifier_flags();
                unsafe {
                    Self::post_tagged_with_flags(
                        CGEventCreateMouseEvent(null_mut(), K_CG_EVENT_MOUSE_MOVED, pos, 0),
                        flags,
                    );
                }
                Ok(())
            }
            InputEvent::MouseButton { button, pressed } => {
                {
                    let mut g = self.pressed_buttons.lock();
                    if pressed {
                        g.insert(button);
                    } else {
                        g.remove(&button);
                    }
                }
                let pos = self.current_or_cached_cursor();
                let click_state = {
                    let mut tr = self.click_tracker.lock();
                    if pressed {
                        let now = Instant::now();
                        let same_spot = (pos.x - tr.last_pos.x).hypot(pos.y - tr.last_pos.y) <= 6.0;
                        let within_window = tr
                            .last_time
                            .map(|t| now.duration_since(t) <= Duration::from_millis(450))
                            .unwrap_or(false);
                        if tr.last_button == Some(button) && same_spot && within_window {
                            tr.click_count = (tr.click_count % 3) + 1;
                        } else {
                            tr.click_count = 1;
                        }
                        tr.last_time = Some(now);
                        tr.last_pos = pos;
                        tr.last_button = Some(button);
                        tr.click_count
                    } else {
                        tr.click_count.max(1)
                    }
                };

                let (ev_type, btn_num) = match (button, pressed) {
                    (MouseButton::Left, true) => (K_CG_EVENT_LEFT_MOUSE_DOWN, 0),
                    (MouseButton::Left, false) => (K_CG_EVENT_LEFT_MOUSE_UP, 0),
                    (MouseButton::Right, true) => (K_CG_EVENT_RIGHT_MOUSE_DOWN, 1),
                    (MouseButton::Right, false) => (K_CG_EVENT_RIGHT_MOUSE_UP, 1),
                    (MouseButton::Middle, true) => (K_CG_EVENT_OTHER_MOUSE_DOWN, 2),
                    (MouseButton::Middle, false) => (K_CG_EVENT_OTHER_MOUSE_UP, 2),
                    (MouseButton::Back, true) => (K_CG_EVENT_OTHER_MOUSE_DOWN, 3),
                    (MouseButton::Back, false) => (K_CG_EVENT_OTHER_MOUSE_UP, 3),
                    (MouseButton::Forward, true) => (K_CG_EVENT_OTHER_MOUSE_DOWN, 4),
                    (MouseButton::Forward, false) => (K_CG_EVENT_OTHER_MOUSE_UP, 4),
                };
                let flags = self.active_modifier_flags();
                unsafe {
                    let ev = CGEventCreateMouseEvent(null_mut(), ev_type, pos, btn_num);
                    if !ev.is_null() {
                        CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_CLICK_STATE, click_state);
                        Self::post_tagged_with_flags(ev, flags);
                    }
                }
                Ok(())
            }
            InputEvent::MouseWheel { dx, dy } => {
                let y_px = dy / 4;
                let x_px = dx / 4;
                let flags = self.active_modifier_flags();
                unsafe {
                    Self::post_tagged_with_flags(
                        CGEventCreateScrollWheelEvent2(
                            null_mut(),
                            K_CG_SCROLL_EVENT_UNIT_PIXEL,
                            2,
                            y_px,
                            x_px,
                            0,
                        ),
                        flags,
                    );
                }
                Ok(())
            }
            InputEvent::Key { code, pressed } => {
                let mapped = maybe_swap_key(code, swap_ctrl_meta);
                {
                    let mut g = self.pressed_keys.lock();
                    if pressed {
                        g.insert(mapped);
                    } else {
                        g.remove(&mapped);
                    }
                }
                let flags = self.active_modifier_flags();
                if let Some(vk) = mapped.to_macos_keycode() {
                    unsafe {
                        Self::post_tagged_with_flags(
                            CGEventCreateKeyboardEvent(null_mut(), vk, pressed),
                            flags,
                        );
                    }
                }
                Ok(())
            }
            InputEvent::ReleaseAll => self.release_all(),
        }
    }

    fn warp_to_edge(&self, edge: Edge, normalized_pos: f32) -> Result<(i32, i32), InputError> {
        let screen = self.refresh_screen_info();
        let (x, y) = edge_entry_coords(&screen, edge, normalized_pos);
        self.warp_to(x, y)?;
        Ok((x, y))
    }

    fn warp_to(&self, x: i32, y: i32) -> Result<(), InputError> {
        let pos = CGPoint {
            x: x as f64,
            y: y as f64,
        };
        self.set_cached_cursor(pos);
        unsafe {
            CGWarpMouseCursorPosition(pos);
        }
        Ok(())
    }

    fn release_all(&self) -> Result<(), InputError> {
        let keys: Vec<KeyCode> = self.pressed_keys.lock().drain().collect();
        for k in keys {
            if let Some(vk) = k.to_macos_keycode() {
                unsafe {
                    Self::post_tagged(CGEventCreateKeyboardEvent(null_mut(), vk, false));
                }
            }
        }
        let buttons: Vec<MouseButton> = self.pressed_buttons.lock().drain().collect();
        let pos = self.current_or_cached_cursor();
        for b in buttons {
            let (ev_type, num) = match b {
                MouseButton::Left => (K_CG_EVENT_LEFT_MOUSE_UP, 0),
                MouseButton::Right => (K_CG_EVENT_RIGHT_MOUSE_UP, 1),
                MouseButton::Middle => (K_CG_EVENT_OTHER_MOUSE_UP, 2),
                MouseButton::Back => (K_CG_EVENT_OTHER_MOUSE_UP, 3),
                MouseButton::Forward => (K_CG_EVENT_OTHER_MOUSE_UP, 4),
            };
            unsafe {
                Self::post_tagged(CGEventCreateMouseEvent(null_mut(), ev_type, pos, num));
            }
        }
        Ok(())
    }

    fn screen_info(&self) -> ScreenInfo {
        self.refresh_screen_info()
    }
}

pub fn create_injector() -> Result<Box<dyn InputInjector>, InputError> {
    let initial_pos = MacInjector::current_cursor_pos();
    Ok(Box::new(MacInjector {
        pressed_keys: Mutex::new(HashSet::new()),
        pressed_buttons: Mutex::new(HashSet::new()),
        click_tracker: Mutex::new(ClickTracker {
            last_time: None,
            last_pos: initial_pos,
            last_button: None,
            click_count: 0,
        }),
        cached_screen: Mutex::new(CachedMacScreen {
            info: get_screen_info(),
            updated_at: Instant::now(),
        }),
        cached_cursor: Mutex::new(CachedMacCursor {
            pos: initial_pos,
            updated_at: Instant::now(),
        }),
    }))
}
