use crate::{
    decode_file_uri_to_path, desktop_drop_target, edge_entry_coords, maybe_swap_key,
    shorten_display_path, CapturedEvent, ClientDragEvent, GlobalHotkey, HotkeySpec,
    InputCaptureHandle, InputError, InputInjector, ModifierState, PlatformDiagnostics,
};
use crosslink_protocol::{
    DropTargetInfo, DropTargetKind, Edge, HandoffKind, InputEvent, KeyCode, MonitorRect,
    MouseButton, OsKind, ScreenInfo,
};
use libc::c_void;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::ffi::CStr;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, OnceLock};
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
type AXUIElementRef = *mut c_void;
type AXValueRef = *const c_void;

const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;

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
const K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFFFFFF;

// Event fields
const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
const K_CG_MOUSE_EVENT_BUTTON_NUMBER: u32 = 3;
const K_CG_MOUSE_EVENT_DELTA_X: u32 = 4;
const K_CG_MOUSE_EVENT_DELTA_Y: u32 = 5;
const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
const K_CG_SCROLL_WHEEL_DELTA_AXIS_1: u32 = 11;
const K_CG_SCROLL_WHEEL_DELTA_AXIS_2: u32 = 12;
const K_CG_EVENT_SOURCE_USER_DATA: u32 = 42;
const K_CG_SCROLL_WHEEL_EVENT_IS_CONTINUOUS: u32 = 88;
const K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_1: u32 = 96;
const K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_2: u32 = 97;

// Modifier flags (CGEventFlags) & device-dependent left/right masks (IOLLEvent.h)
const K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT: u64 = 0x0001_0000;
const K_CG_EVENT_FLAG_MASK_SHIFT: u64 = 0x0002_0000;
const K_CG_EVENT_FLAG_MASK_CONTROL: u64 = 0x0004_0000;
const K_CG_EVENT_FLAG_MASK_ALTERNATE: u64 = 0x0008_0000;
const K_CG_EVENT_FLAG_MASK_COMMAND: u64 = 0x0010_0000;
const K_CG_EVENT_FLAG_MASK_NUMERIC_PAD: u64 = 0x0020_0000;
const K_CG_EVENT_FLAG_MASK_SECONDARY_FN: u64 = 0x0080_0000;
const K_CG_EVENT_FLAG_MASK_NON_COALESCED: u64 = 0x0000_0100;

const NX_DEVICELCTLKEYMASK: u64 = 0x0000_0001;
const NX_DEVICELSHIFTKEYMASK: u64 = 0x0000_0002;
const NX_DEVICERSHIFTKEYMASK: u64 = 0x0000_0004;
const NX_DEVICELCMDKEYMASK: u64 = 0x0000_0008;
const NX_DEVICERCMDKEYMASK: u64 = 0x0000_0010;
const NX_DEVICELALTKEYMASK: u64 = 0x0000_0020;
const NX_DEVICERALTKEYMASK: u64 = 0x0000_0040;
const NX_DEVICERCTLKEYMASK: u64 = 0x0000_2000;

const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_SESSION_EVENT_TAP: u32 = 1;
const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
const K_CG_EVENT_TAP_OPTION_DEFAULT: u32 = 0;
const K_CG_EVENT_TAP_OPTION_LISTEN_ONLY: u32 = 1;
const K_CG_SCROLL_EVENT_UNIT_PIXEL: u32 = 0;
const K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE: i32 = 0;
const K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE: i32 = 1;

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
    static kCGWindowOwnerName: CFStringRef;
    static kCGWindowName: CFStringRef;
    static kCGWindowNumber: CFStringRef;

    fn CGMainDisplayID() -> u32;
    fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut u32,
        display_count: *mut u32,
    ) -> i32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGDisplayCopyDisplayMode(display: u32) -> *const c_void;
    fn CGDisplayModeGetPixelWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeRelease(mode: *const c_void);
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
    fn CGEventTapIsEnabled(tap: CFMachPortRef) -> bool;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventGetFlags(event: CGEventRef) -> u64;
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventSetType(event: CGEventRef, event_type: u32);
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventGetDoubleValueField(event: CGEventRef, field: u32) -> f64;
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventSourceCreate(state_id: i32) -> *mut c_void;
    fn CGEventSourceFlagsState(state_id: i32) -> u64;
    fn CGEventSourceButtonState(state_id: i32, button: u32) -> bool;
    fn CGEventSourceSetLocalEventsSuppressionInterval(source: *mut c_void, seconds: f64);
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
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut u8,
        buffer_size: isize,
        encoding: u32,
    ) -> bool;
    fn CFGetTypeID(cf: *const c_void) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFURLGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(boolean: *const c_void) -> bool;
    fn CFURLGetString(an_url: CFURLRef) -> CFStringRef;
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
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut *const c_void,
    ) -> i32;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *const c_void,
    ) -> i32;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> i32;
    fn AXValueGetValue(value: AXValueRef, value_type: u32, value_ptr: *mut c_void) -> bool;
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
            let scale_factor = {
                let mode = CGDisplayCopyDisplayMode(id);
                if !mode.is_null() {
                    let px_w = CGDisplayModeGetPixelWidth(mode) as f32;
                    CGDisplayModeRelease(mode);
                    if w > 0 && px_w > 0.0 {
                        (px_w / w as f32).clamp(1.0, 4.0)
                    } else {
                        1.0
                    }
                } else {
                    1.0
                }
            };
            monitors.push(MonitorRect {
                x,
                y,
                width: w.max(1),
                height: h.max(1),
                scale_factor,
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
    let listen_ok = unsafe { CGPreflightListenEventAccess() };
    let mut warnings = Vec::new();
    if !trusted {
        warnings.push(
            "未授予 macOS 辅助功能权限：请在「系统设置 -> 隐私与安全性 -> 辅助功能」中允许 CrossLink。"
                .to_string(),
        );
    } else if !listen_ok {
        warnings.push(
            "建议同时开启「系统设置 -> 隐私与安全性 -> 输入监控」中的 CrossLink 开关，以确保 macOS 作为主控端时鼠标/键盘无缝穿越到 Windows。"
                .to_string(),
        );
    }
    PlatformDiagnostics {
        os: OsKind::MacOS,
        display_server: "Quartz / CoreGraphics".to_string(),
        capture_ready: trusted,
        inject_ready: trusted,
        is_elevated: false,
        warnings,
    }
}

#[link(name = "AppKit", kind = "framework")]
extern "C" {}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const libc::c_char) -> *mut c_void;
    fn sel_registerName(name: *const libc::c_char) -> *mut c_void;
    fn objc_msgSend();
}

#[derive(Clone, Debug)]
struct HitWindowInfo {
    owner_pid: i32,
    window_id: i32,
    owner_name: String,
    window_name: String,
    bounds: CGRect,
}

struct FinderDirCache {
    window_id: i32,
    window_name: String,
    at: Instant,
    path: Option<PathBuf>,
    applescript_denied: bool,
}

static FINDER_DIR_CACHE: OnceLock<Mutex<Option<FinderDirCache>>> = OnceLock::new();

unsafe fn cf_str_create(s: &str) -> CFStringRef {
    CFStringCreateWithBytes(
        null(),
        s.as_ptr(),
        s.len() as isize,
        K_CF_STRING_ENCODING_UTF8,
        false,
    )
}

unsafe fn cf_str_to_rust(cf: *const c_void) -> Option<String> {
    if cf.is_null() || CFGetTypeID(cf) != CFStringGetTypeID() {
        return None;
    }
    let mut buf = [0u8; 4096];
    if CFStringGetCString(
        cf as CFStringRef,
        buf.as_mut_ptr(),
        buf.len() as isize,
        K_CF_STRING_ENCODING_UTF8,
    ) {
        if let Ok(cstr) = CStr::from_bytes_until_nul(&buf) {
            return cstr.to_str().ok().map(|s| s.to_string());
        }
    }
    None
}

unsafe fn find_topmost_window_at(pt: CGPoint) -> Option<HitWindowInfo> {
    let self_pid = std::process::id() as i32;
    let list = CGWindowListCopyWindowInfo(
        K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
        0,
    );
    if list.is_null() {
        return None;
    }
    let count = CFArrayGetCount(list);
    let mut found: Option<HitWindowInfo> = None;

    for i in 0..count {
        let dict = CFArrayGetValueAtIndex(list, i) as CFDictionaryRef;
        if dict.is_null() {
            continue;
        }
        let pid_val = CFDictionaryGetValue(dict, kCGWindowOwnerPID);
        let mut pid: i32 = 0;
        if !pid_val.is_null() {
            let _ = CFNumberGetValue(
                pid_val,
                K_CF_NUMBER_SINT32_TYPE,
                (&mut pid as *mut i32) as *mut c_void,
            );
        }
        // Skip CrossLink's own windows (including the transparent fullscreen Overlay HUD).
        if pid == self_pid {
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
        if !CGRectMakeWithDictionaryRepresentation(bounds_dict, &mut rect)
            || rect.size.width <= 1.0
            || rect.size.height <= 1.0
        {
            continue;
        }

        if pt.x >= rect.origin.x
            && pt.x <= rect.origin.x + rect.size.width
            && pt.y >= rect.origin.y
            && pt.y <= rect.origin.y + rect.size.height
        {
            let owner_name = cf_str_to_rust(CFDictionaryGetValue(dict, kCGWindowOwnerName))
                .unwrap_or_default();
            if matches!(
                owner_name.as_str(),
                "Window Server" | "Dock" | "Control Center" | "Notification Center"
            ) {
                continue;
            }
            let window_name =
                cf_str_to_rust(CFDictionaryGetValue(dict, kCGWindowName)).unwrap_or_default();
            let mut window_id: i32 = 0;
            let num_val = CFDictionaryGetValue(dict, kCGWindowNumber);
            if !num_val.is_null() {
                let _ = CFNumberGetValue(
                    num_val,
                    K_CF_NUMBER_SINT32_TYPE,
                    (&mut window_id as *mut i32) as *mut c_void,
                );
            }
            found = Some(HitWindowInfo {
                owner_pid: pid,
                window_id,
                owner_name,
                window_name,
                bounds: rect,
            });
            break;
        }
    }

    CFRelease(list);
    found
}

unsafe fn ax_copy_attr(elem: AXUIElementRef, attr_name: &str) -> *const c_void {
    let key = cf_str_create(attr_name);
    if key.is_null() {
        return null();
    }
    let mut val: *const c_void = null();
    let err = AXUIElementCopyAttributeValue(elem, key, &mut val);
    CFRelease(key);
    if err == 0 {
        val
    } else {
        null()
    }
}

unsafe fn ax_value_to_path(val: *const c_void) -> Option<PathBuf> {
    if val.is_null() {
        return None;
    }
    if CFGetTypeID(val) == CFURLGetTypeID() {
        let mut buf = [0u8; 4096];
        if CFURLGetFileSystemRepresentation(
            val as CFURLRef,
            true,
            buf.as_mut_ptr(),
            buf.len() as isize,
        ) {
            if let Ok(cstr) = CStr::from_bytes_until_nul(&buf) {
                if let Ok(s) = cstr.to_str() {
                    return Some(PathBuf::from(s));
                }
            }
        }
        let sref = CFURLGetString(val as CFURLRef);
        if let Some(s) = cf_str_to_rust(sref) {
            return decode_file_uri_to_path(&s);
        }
        return None;
    }
    if let Some(s) = cf_str_to_rust(val) {
        if let Some(p) = decode_file_uri_to_path(&s) {
            return Some(p);
        }
        if s.starts_with('/') {
            return Some(PathBuf::from(s));
        }
    }
    None
}

unsafe fn find_matching_ax_window(
    app_elem: AXUIElementRef,
    hit: &HitWindowInfo,
) -> Option<(AXUIElementRef, CFArrayRef)> {
    let wins_val = ax_copy_attr(app_elem, "AXWindows");
    if wins_val.is_null() || CFGetTypeID(wins_val) != CFArrayGetTypeID() {
        if !wins_val.is_null() {
            CFRelease(wins_val);
        }
        return None;
    }
    let count = CFArrayGetCount(wins_val as CFArrayRef);
    let mut best_elem: AXUIElementRef = null_mut();
    let mut best_score = f64::MAX;

    for i in 0..count {
        let win = CFArrayGetValueAtIndex(wins_val as CFArrayRef, i) as AXUIElementRef;
        if win.is_null() {
            continue;
        }
        let mut pos = CGPoint { x: 0.0, y: 0.0 };
        let mut size = CGSize {
            width: 0.0,
            height: 0.0,
        };
        let pos_val = ax_copy_attr(win, "AXPosition");
        let has_pos = if !pos_val.is_null() {
            let ok = AXValueGetValue(
                pos_val as AXValueRef,
                K_AX_VALUE_CGPOINT_TYPE,
                (&mut pos as *mut CGPoint) as *mut c_void,
            );
            CFRelease(pos_val);
            ok
        } else {
            false
        };
        let size_val = ax_copy_attr(win, "AXSize");
        let has_size = if !size_val.is_null() {
            let ok = AXValueGetValue(
                size_val as AXValueRef,
                K_AX_VALUE_CGSIZE_TYPE,
                (&mut size as *mut CGSize) as *mut c_void,
            );
            CFRelease(size_val);
            ok
        } else {
            false
        };

        let mut score = 10_000.0;
        if has_pos && has_size {
            score = (pos.x - hit.bounds.origin.x).abs()
                + (pos.y - hit.bounds.origin.y).abs()
                + (size.width - hit.bounds.size.width).abs()
                + (size.height - hit.bounds.size.height).abs();
        }
        if !hit.window_name.is_empty() {
            let title_val = ax_copy_attr(win, "AXTitle");
            if !title_val.is_null() {
                if let Some(t) = cf_str_to_rust(title_val) {
                    if t == hit.window_name {
                        score -= 50.0;
                    }
                }
                CFRelease(title_val);
            }
        }
        if score < best_score {
            best_score = score;
            best_elem = win;
        }
    }

    if !best_elem.is_null() {
        Some((best_elem, wins_val as CFArrayRef))
    } else {
        CFRelease(wins_val);
        None
    }
}

unsafe fn ax_resolve_window_directory(hit: &HitWindowInfo) -> Option<PathBuf> {
    if !AXIsProcessTrusted() || hit.owner_pid <= 0 {
        return None;
    }
    let app_elem = AXUIElementCreateApplication(hit.owner_pid);
    if app_elem.is_null() {
        return None;
    }

    let mut resolved: Option<PathBuf> = None;
    if let Some((win_elem, wins_arr)) = find_matching_ax_window(app_elem, hit) {
        for attr in ["AXDocument", "AXURL"] {
            let val = ax_copy_attr(win_elem, attr);
            if !val.is_null() {
                let candidate = ax_value_to_path(val);
                CFRelease(val);
                if let Some(p) = candidate {
                    if p.is_dir() {
                        resolved = Some(p);
                        break;
                    }
                }
            }
        }
        CFRelease(wins_arr);
    }

    CFRelease(app_elem);
    resolved
}

fn finder_applescript_dir_cached(hit: &HitWindowInfo, cur: CGPoint) -> Option<PathBuf> {
    let cache = FINDER_DIR_CACHE.get_or_init(|| Mutex::new(None));
    {
        let g = cache.lock();
        if let Some(ref c) = *g {
            if c.applescript_denied {
                return None;
            }
            if c.window_id == hit.window_id
                && c.window_name == hit.window_name
                && c.at.elapsed() < Duration::from_secs(2)
            {
                return c.path.clone();
            }
        }
    }

    let cx = cur.x.round() as i32;
    let cy = cur.y.round() as i32;
    let wid = hit.window_id;
    let script = format!(
        r#"
tell application "Finder"
    try
        repeat with w in Finder windows
            try
                if (id of w) is {wid} then
                    return POSIX path of (target of w as alias)
                end if
            end try
        end repeat
        repeat with w in Finder windows
            try
                set b to bounds of w
                if (item 1 of b) <= {cx} and {cx} <= (item 3 of b) and (item 2 of b) <= {cy} and {cy} <= (item 4 of b) then
                    return POSIX path of (target of w as alias)
                end if
            end try
        end repeat
        if (count of Finder windows) > 0 then
            return POSIX path of (target of front Finder window as alias)
        end if
    end try
end tell
return ""
"#
    );

    let out = std::process::Command::new("osascript")
        .arg("-e")
        .arg(script)
        .output()
        .ok()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    let denied = !out.status.success()
        && (stderr.contains("-1743")
            || stderr.contains("Not authorized")
            || stderr.contains("not permitted"));

    let path = if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            let trimmed = if s.len() > 1 {
                s.trim_end_matches('/')
            } else {
                s.as_str()
            };
            let p = PathBuf::from(trimmed);
            if p.is_dir() {
                Some(p)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let mut g = cache.lock();
    *g = Some(FinderDirCache {
        window_id: hit.window_id,
        window_name: hit.window_name.clone(),
        at: Instant::now(),
        path: path.clone(),
        applescript_denied: denied,
    });
    path
}

fn is_macos_file_manager(owner_name: &str) -> bool {
    matches!(
        owner_name,
        "Finder" | "访达" | "Path Finder" | "ForkLift" | "QSpace" | "QSpace Pro" | "Commander One" | "Marta"
    )
}

/// Probe the exact macOS drop target under the cursor:
/// Desktop (`~/Desktop`), open Finder/file-manager window directory (via zero-popup AXDocument
/// + cached Finder AppleScript fallback), or another application window.
pub fn probe_drop_target_at_cursor() -> DropTargetInfo {
    let cur = MacInjector::current_cursor_pos();
    let hit = unsafe { find_topmost_window_at(cur) };

    let Some(hit) = hit else {
        return desktop_drop_target("Finder");
    };

    // Finder's full-screen desktop icons surface occasionally appears with empty title.
    if (hit.owner_name == "Finder" || hit.owner_name == "访达") && hit.window_name.is_empty() {
        let main_rect = unsafe { CGDisplayBounds(CGMainDisplayID()) };
        if hit.bounds.size.width >= main_rect.size.width - 4.0
            && hit.bounds.size.height >= main_rect.size.height - 4.0
        {
            return desktop_drop_target("Finder");
        }
    }

    if is_macos_file_manager(&hit.owner_name) {
        let dir = unsafe { ax_resolve_window_directory(&hit) }.or_else(|| {
            if hit.owner_name == "Finder" || hit.owner_name == "访达" {
                finder_applescript_dir_cached(&hit, cur)
            } else {
                None
            }
        });
        if let Some(dir) = dir {
            return DropTargetInfo {
                kind: DropTargetKind::Directory,
                display_label: shorten_display_path(&dir),
                directory_path: Some(dir.to_string_lossy().to_string()),
                app_name: hit.owner_name,
            };
        }
    }

    let label = if !hit.owner_name.is_empty()
        && !hit.window_name.is_empty()
        && hit.window_name != hit.owner_name
    {
        let short_win: String = if hit.window_name.chars().count() > 18 {
            format!("{}…", hit.window_name.chars().take(17).collect::<String>())
        } else {
            hit.window_name.clone()
        };
        format!("{} · {}", hit.owner_name, short_win)
    } else if !hit.owner_name.is_empty() {
        hit.owner_name.clone()
    } else if !hit.window_name.is_empty() {
        hit.window_name.clone()
    } else {
        "当前窗口".to_string()
    };

    DropTargetInfo {
        kind: DropTargetKind::AppWindow,
        directory_path: None,
        display_label: label,
        app_name: hit.owner_name,
    }
}

/// Detect whether the cursor is directly over the macOS Desktop (not covered by any normal
/// layer-0 application window) using zero-permission CoreGraphics window list queries.
pub fn is_cursor_over_desktop() -> bool {
    probe_drop_target_at_cursor().kind == DropTargetKind::Desktop
}

/// Bring the exact macOS application & window currently under the cursor to the front
/// using `NSRunningApplication` + Accessibility `AXRaise`/`AXMain`, so Cmd+V lands inside
/// the hovered window even if another app was previously active.
pub fn focus_window_under_cursor() {
    let cur = MacInjector::current_cursor_pos();
    unsafe {
        let Some(hit) = find_topmost_window_at(cur) else {
            return;
        };
        if hit.owner_pid <= 0 {
            return;
        }

        // 1. Activate owning NSRunningApplication without stealing unrelated spaces unnecessarily.
        let cls = objc_getClass(b"NSRunningApplication\0".as_ptr() as *const libc::c_char);
        if !cls.is_null() {
            let sel_by_pid = sel_registerName(
                b"runningApplicationWithProcessIdentifier:\0".as_ptr() as *const libc::c_char,
            );
            let msg_by_pid: unsafe extern "C" fn(*mut c_void, *mut c_void, i32) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let running_app = msg_by_pid(cls, sel_by_pid, hit.owner_pid);
            if !running_app.is_null() {
                let sel_act =
                    sel_registerName(b"activateWithOptions:\0".as_ptr() as *const libc::c_char);
                let msg_act: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> u8 =
                    std::mem::transmute(objc_msgSend as *const ());
                // NSApplicationActivateIgnoringOtherApps = 1 << 1 = 2
                let _ = msg_act(running_app, sel_act, 2);
            }
        }

        // 2. Raise the exact window underneath the cursor via Accessibility API.
        if AXIsProcessTrusted() {
            let app_elem = AXUIElementCreateApplication(hit.owner_pid);
            if !app_elem.is_null() {
                if let Some((win_elem, wins_arr)) = find_matching_ax_window(app_elem, &hit) {
                    let k_main = cf_str_create("AXMain");
                    if !k_main.is_null() {
                        let _ = AXUIElementSetAttributeValue(win_elem, k_main, kCFBooleanTrue);
                        CFRelease(k_main);
                    }
                    let k_raise = cf_str_create("AXRaise");
                    if !k_raise.is_null() {
                        let _ = AXUIElementPerformAction(win_elem, k_raise);
                        CFRelease(k_raise);
                    }
                    CFRelease(wins_arr);
                }
                CFRelease(app_elem);
            }
        }
    }
}

pub fn get_cursor_position() -> (i32, i32) {
    let p = MacInjector::current_cursor_pos();
    (p.x.round() as i32, p.y.round() as i32)
}

/// Query the PID of the currently frontmost macOS application via `NSWorkspace`.
unsafe fn frontmost_application_pid() -> Option<i32> {
    let cls = objc_getClass(b"NSWorkspace\0".as_ptr() as *const libc::c_char);
    if cls.is_null() {
        return None;
    }
    let sel_shared = sel_registerName(b"sharedWorkspace\0".as_ptr() as *const libc::c_char);
    let msg_obj: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
        std::mem::transmute(objc_msgSend as *const ());
    let ws = msg_obj(cls, sel_shared);
    if ws.is_null() {
        return None;
    }
    let sel_front = sel_registerName(b"frontmostApplication\0".as_ptr() as *const libc::c_char);
    let app = msg_obj(ws, sel_front);
    if app.is_null() {
        return None;
    }
    let sel_pid = sel_registerName(b"processIdentifier\0".as_ptr() as *const libc::c_char);
    let msg_pid: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32 =
        std::mem::transmute(objc_msgSend as *const ());
    let pid = msg_pid(app, sel_pid);
    if pid > 0 {
        Some(pid)
    } else {
        None
    }
}

/// Query the frontmost app's `AXFocusedWindow -> AXFullScreen` boolean attribute via Accessibility.
/// Returns `Some(true)` only for true macOS native fullscreen Spaces/videos, `Some(false)` for
/// normal desktop/maximized windows (even when macOS Auto-Hide Menu Bar is enabled!), and `None`
/// if the app does not expose Accessibility window attributes (e.g. raw exclusive Metal games).
unsafe fn query_frontmost_ax_fullscreen(front_pid: i32) -> Option<bool> {
    if !AXIsProcessTrusted() {
        return None;
    }
    let app_elem = AXUIElementCreateApplication(front_pid);
    if app_elem.is_null() {
        return None;
    }
    let k_focused = cf_str_create("AXFocusedWindow");
    let mut win_val: *const c_void = null();
    let mut result: Option<bool> = None;
    if !k_focused.is_null() {
        if AXUIElementCopyAttributeValue(app_elem, k_focused, &mut win_val) == 0 && !win_val.is_null() {
            let k_fs = cf_str_create("AXFullScreen");
            if !k_fs.is_null() {
                let mut fs_val: *const c_void = null();
                if AXUIElementCopyAttributeValue(win_val as AXUIElementRef, k_fs, &mut fs_val) == 0
                    && !fs_val.is_null()
                {
                    if CFGetTypeID(fs_val) == CFBooleanGetTypeID() {
                        result = Some(CFBooleanGetValue(fs_val));
                    }
                    CFRelease(fs_val);
                }
                CFRelease(k_fs);
            }
            CFRelease(win_val);
        }
        CFRelease(k_focused);
    }
    CFRelease(app_elem);
    result
}

static APP_NAP_ACTIVITY_TOKEN: OnceLock<usize> = OnceLock::new();

/// Opt out of macOS App Nap via `NSProcessInfo.beginActivityWithOptions:reason:` so minimizing or
/// hiding the CrossLink window never throttles background event taps, timers, or LAN sockets
/// (while still allowing normal system idle sleep).
pub fn disable_app_nap() {
    APP_NAP_ACTIVITY_TOKEN.get_or_init(|| unsafe {
        let cls = objc_getClass(b"NSProcessInfo\0".as_ptr() as *const libc::c_char);
        if cls.is_null() {
            return 0;
        }
        let sel_info = sel_registerName(b"processInfo\0".as_ptr() as *const libc::c_char);
        let msg_obj: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let info = msg_obj(cls, sel_info);
        if info.is_null() {
            return 0;
        }
        let reason = make_cf_string(b"CrossLink KVM background input routing");
        if reason.is_null() {
            return 0;
        }
        // NSActivityUserInitiatedAllowingIdleSystemSleep (0x00EF_FFFF)
        // | NSActivityLatencyCritical (0xFF_0000_0000)
        const OPTIONS: u64 = 0x0000_00FF_00EF_FFFF;
        let sel_begin = sel_registerName(
            b"beginActivityWithOptions:reason:\0".as_ptr() as *const libc::c_char,
        );
        let msg_begin: unsafe extern "C" fn(*mut c_void, *mut c_void, u64, CFStringRef) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let token = msg_begin(info, sel_begin, OPTIONS, reason);
        CFRelease(reason);
        if token.is_null() {
            return 0;
        }
        let sel_retain = sel_registerName(b"retain\0".as_ptr() as *const libc::c_char);
        msg_obj(token, sel_retain) as usize
    });
}

/// Detect whether the *currently frontmost* application holds a true fullscreen window
/// (native macOS Fullscreen Space / exclusive game). Uses Accessibility `AXFullScreen` first
/// so maximized desktop windows — even with macOS Auto-Hide Menu Bar enabled — NEVER falsely
/// block Host edge crossing!
pub fn is_foreground_fullscreen() -> bool {
    unsafe {
        let self_pid = std::process::id() as i32;
        let Some(front_pid) = frontmost_application_pid() else {
            return false;
        };
        if front_pid == self_pid {
            return false;
        }

        // Fast & exact path: trust macOS Accessibility's native `AXFullScreen` attribute whenever exposed.
        if let Some(is_ax_fs) = query_frontmost_ax_fullscreen(front_pid) {
            return is_ax_fs;
        }

        let mut displays = [0u32; 16];
        let mut dcount = 0u32;
        if CGGetActiveDisplayList(displays.len() as u32, displays.as_mut_ptr(), &mut dcount) != 0
            || dcount == 0
        {
            return false;
        }
        let disp_rects: Vec<CGRect> = displays[..dcount as usize]
            .iter()
            .map(|&id| CGDisplayBounds(id))
            .collect();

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
            let mut pid: i32 = 0;
            if pid_val.is_null()
                || !CFNumberGetValue(
                    pid_val,
                    K_CF_NUMBER_SINT32_TYPE,
                    (&mut pid as *mut i32) as *mut c_void,
                )
                || pid != front_pid
            {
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
            let owner_name = cf_str_to_rust(CFDictionaryGetValue(dict, kCGWindowOwnerName))
                .unwrap_or_default();
            if matches!(
                owner_name.as_str(),
                "Finder"
                    | "Dock"
                    | "Window Server"
                    | "WindowManager"
                    | "Wallpaper"
                    | "WallpaperVideoExtension"
                    | "Control Center"
                    | "Notification Center"
                    | "Spotlight"
                    | "loginwindow"
                    | "SystemUIServer"
            ) {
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
            if CGRectMakeWithDictionaryRepresentation(bounds_dict, &mut rect) {
                let covers_display = disp_rects.iter().any(|d| {
                    rect.origin.x <= d.origin.x + 1.0
                        && rect.origin.y <= d.origin.y + 1.0
                        && rect.size.width >= d.size.width - 1.0
                        && rect.size.height >= d.size.height - 1.0
                });
                if covers_display {
                    fullscreen = true;
                    break;
                }
            }
        }
        CFRelease(list);
        fullscreen
    }
}

/// Check whether the primary mouse button is currently held down on macOS (checks BOTH
/// combined session state — which includes remote Host-injected clicks on Client — AND
/// physical HID hardware state for local trackpad/mouse drags).
pub fn is_left_button_down() -> bool {
    unsafe {
        CGEventSourceButtonState(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE, 0)
            || CGEventSourceButtonState(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE, 0)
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
    unsafe {
        if !CGPreflightListenEventAccess() {
            let _ = CGRequestListenEventAccess();
        }
    }
    let _ = std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        .spawn();
}

/// Never replace a working distribution signature with a local ad-hoc one.
fn repair_app_bundle() -> Vec<&'static str> {
    use std::process::Command;

    let Some(bundle) = current_app_bundle_path() else {
        return Vec::new();
    };
    let check = Command::new("/usr/bin/codesign")
        .arg("-dv")
        .arg(&bundle)
        .output();
    let Ok(check) = check else {
        return Vec::new();
    };
    if check.status.success() && !String::from_utf8_lossy(&check.stderr).contains("linker-signed") {
        return Vec::new();
    }

    let mut steps = Vec::new();
    if Command::new("/usr/bin/codesign")
        .args(["--force", "--deep", "--sign", "-"])
        .arg(&bundle)
        .output()
        .is_ok_and(|out| out.status.success())
    {
        steps.push("已自动整包封签 (.app)");
    }
    if Command::new("/usr/bin/xattr")
        .args(["-d", "com.apple.quarantine"])
        .arg(&bundle)
        .output()
        .is_ok_and(|out| out.status.success())
    {
        steps.push("已清除隔离属性");
    }
    steps
}

fn reset_accessibility() -> bool {
    use std::process::Command;

    Command::new("/usr/bin/tccutil")
        .args(["reset", "Accessibility", "dev.crosslink.kvm"])
        .output()
        .is_ok_and(|out| out.status.success())
}

pub fn repair_accessibility_permissions(force_resign: bool) -> Result<String, InputError> {
    use std::process::Command;

    let steps = crate::macos_repair::prepare(
        force_resign && current_app_bundle_path().is_some(),
        || unsafe { AXIsProcessTrusted() },
        repair_app_bundle,
        reset_accessibility,
    );
    let already_trusted = prompt_accessibility_permission();
    let listen_ok = unsafe {
        if CGPreflightListenEventAccess() {
            true
        } else {
            CGRequestListenEventAccess()
        }
    };
    if !already_trusted {
        let _ = Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .spawn();
    } else if !listen_ok {
        let _ = Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent")
            .spawn();
    }

    if already_trusted && listen_ok {
        Ok("macOS 辅助功能与输入监控权限已全部就绪！".to_string())
    } else if already_trusted {
        Ok("辅助功能已就绪，已打开「输入监控」设置页，请勾选 CrossLink KVM 以确保 macOS 主控端丝滑穿越到 Windows。".to_string())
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
    stopped: AtomicBool,
    anchor_x: AtomicI32,
    anchor_y: AtomicI32,
    ctrl_down: AtomicBool,
    alt_down: AtomicBool,
    shift_down: AtomicBool,
    meta_down: AtomicBool,
    snip_hotkey_packed: AtomicU32,
    connected_edges_mask: AtomicU8,
    remote_file_dragging: AtomicBool,
    pb_modified_this_hold: AtomicBool,
    last_drag_trigger_ms: AtomicU64,
    last_mouse_event_ms: AtomicU64,
    vx: AtomicI32,
    vy: AtomicI32,
    vw: AtomicI32,
    vh: AtomicI32,
    sub_rem: Mutex<(f64, f64)>,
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

    if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT
        || event_type == K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT
    {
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
                state.pb_modified_this_hold.store(false, Ordering::Release);
                let pb = state.drag_pb.load(Ordering::Acquire);
                if !pb.is_null() {
                    let _ = PasteboardSynchronize(pb);
                }
            }
            K_CG_EVENT_LEFT_MOUSE_UP => {
                state.pb_modified_this_hold.store(false, Ordering::Release);
            }
            K_CG_EVENT_LEFT_MOUSE_DRAGGED => {
                state.last_mouse_event_ms.store(now_ms(), Ordering::Relaxed);
                let pb = state.drag_pb.load(Ordering::Acquire);
                if !pb.is_null() {
                    let sync_flags = PasteboardSynchronize(pb);
                    if (sync_flags & K_PASTEBOARD_MODIFIED) != 0 {
                        state.pb_modified_this_hold.store(true, Ordering::Release);
                    }
                }
                let loc = CGEventGetLocation(event);
                let lx = loc.x.round() as i32;
                let ly = loc.y.round() as i32;
                if let Some((edge, normalized_pos)) = detect_mac_connected_edge(state, lx, ly, 4) {
                    if !pb.is_null() && state.pb_modified_this_hold.load(Ordering::Acquire) {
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
                                state.pb_modified_this_hold.store(false, Ordering::Release);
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
                // Do not emit normal LocalMouseMove while left button is dragging so window drags
                // to screen edges never accidentally jump across machines.
            }
            K_CG_EVENT_MOUSE_MOVED
            | K_CG_EVENT_RIGHT_MOUSE_DRAGGED
            | K_CG_EVENT_OTHER_MOUSE_DRAGGED => {
                state.last_mouse_event_ms.store(now_ms(), Ordering::Relaxed);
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
                let shift = (flags & K_CG_EVENT_FLAG_MASK_SHIFT) != 0;
                let meta = (flags & K_CG_EVENT_FLAG_MASK_COMMAND) != 0;
                if !code.is_modifier()
                    && HotkeySpec::matches_packed(
                        state.snip_hotkey_packed.load(Ordering::Relaxed),
                        ctrl,
                        alt,
                        shift,
                        meta,
                        code,
                    )
                {
                    let _ = state
                        .tx
                        .try_send(CapturedEvent::HotkeyTriggered(GlobalHotkey::TriggerSnip));
                    return null_mut();
                }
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
                state
                    .meta_down
                    .store((flags & K_CG_EVENT_FLAG_MASK_COMMAND) != 0, Ordering::Relaxed);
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
            state.last_mouse_event_ms.store(now_ms(), Ordering::Relaxed);
            let mut raw_dx = CGEventGetDoubleValueField(event, K_CG_MOUSE_EVENT_DELTA_X);
            let mut raw_dy = CGEventGetDoubleValueField(event, K_CG_MOUSE_EVENT_DELTA_Y);
            if raw_dx == 0.0 && raw_dy == 0.0 {
                let int_dx = CGEventGetIntegerValueField(event, K_CG_MOUSE_EVENT_DELTA_X);
                let int_dy = CGEventGetIntegerValueField(event, K_CG_MOUSE_EVENT_DELTA_Y);
                if int_dx != 0 || int_dy != 0 {
                    raw_dx = int_dx as f64;
                    raw_dy = int_dy as f64;
                }
            }
            let (dx, dy) = {
                let mut rem = state.sub_rem.lock();
                let fx = raw_dx + rem.0;
                let fy = raw_dy + rem.1;
                let ix = fx.trunc() as i32;
                let iy = fy.trunc() as i32;
                rem.0 = fx - ix as f64;
                rem.1 = fy - iy as f64;
                (ix, iy)
            };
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
            let is_continuous =
                CGEventGetIntegerValueField(event, K_CG_SCROLL_WHEEL_EVENT_IS_CONTINUOUS) != 0;
            let (dx, dy) = if is_continuous {
                // Smooth MacBook Trackpad two-finger scroll: use point deltas (negate X for Win/Linux parity)
                let py = CGEventGetIntegerValueField(event, K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_1)
                    as i32;
                let px = CGEventGetIntegerValueField(event, K_CG_SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_2)
                    as i32;
                (-(px * 4), py * 4)
            } else {
                // Discrete notched mouse wheel: 1 notch = 120 units (standard Windows WHEEL_DELTA)
                let ly = CGEventGetIntegerValueField(event, K_CG_SCROLL_WHEEL_DELTA_AXIS_1) as i32;
                let lx = CGEventGetIntegerValueField(event, K_CG_SCROLL_WHEEL_DELTA_AXIS_2) as i32;
                (-(lx * 120), ly * 120)
            };
            if dx != 0 || dy != 0 {
                let _ = state
                    .tx
                    .try_send(CapturedEvent::RemoteInput(InputEvent::MouseWheel { dx, dy }));
            }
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
                KeyCode::ShiftLeft | KeyCode::ShiftRight => {
                    state.shift_down.store(pressed, Ordering::Relaxed);
                }
                KeyCode::MetaLeft | KeyCode::MetaRight => {
                    state.meta_down.store(pressed, Ordering::Relaxed);
                }
                _ => {}
            }

            if pressed
                && !code.is_modifier()
                && HotkeySpec::matches_packed(
                    state.snip_hotkey_packed.load(Ordering::Relaxed),
                    state.ctrl_down.load(Ordering::Relaxed),
                    state.alt_down.load(Ordering::Relaxed),
                    state.shift_down.load(Ordering::Relaxed),
                    state.meta_down.load(Ordering::Relaxed),
                    code,
                )
            {
                let _ = state
                    .tx
                    .try_send(CapturedEvent::HotkeyTriggered(GlobalHotkey::TriggerSnip));
                return null_mut();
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

            state
                .shift_down
                .store((flags & K_CG_EVENT_FLAG_MASK_SHIFT) != 0, Ordering::Relaxed);
            state
                .ctrl_down
                .store((flags & K_CG_EVENT_FLAG_MASK_CONTROL) != 0, Ordering::Relaxed);
            state
                .alt_down
                .store((flags & K_CG_EVENT_FLAG_MASK_ALTERNATE) != 0, Ordering::Relaxed);
            state
                .meta_down
                .store((flags & K_CG_EVENT_FLAG_MASK_COMMAND) != 0, Ordering::Relaxed);

            // macOS sends a single FLAGS_CHANGED toggle event on CapsLock (no separate key-up).
            // Synthesize a clean press+release tap so Windows/Linux toggles CapsLock/IME cleanly.
            if code == KeyCode::CapsLock {
                let _ = state.tx.try_send(CapturedEvent::RemoteInput(InputEvent::Key {
                    code: KeyCode::CapsLock,
                    pressed: true,
                }));
                let _ = state.tx.try_send(CapturedEvent::RemoteInput(InputEvent::Key {
                    code: KeyCode::CapsLock,
                    pressed: false,
                }));
                return null_mut();
            }

            // Use exact device-dependent Left/Right modifier bits so holding Left Shift while
            // tapping Right Shift reports accurate individual key press/release states.
            let has_device_bits = (flags & 0xFFFF) != 0;
            let pressed = match code {
                KeyCode::ShiftLeft => {
                    if has_device_bits {
                        (flags & NX_DEVICELSHIFTKEYMASK) != 0
                    } else {
                        (flags & K_CG_EVENT_FLAG_MASK_SHIFT) != 0
                    }
                }
                KeyCode::ShiftRight => {
                    if has_device_bits {
                        (flags & NX_DEVICERSHIFTKEYMASK) != 0
                    } else {
                        (flags & K_CG_EVENT_FLAG_MASK_SHIFT) != 0
                    }
                }
                KeyCode::ControlLeft => {
                    if has_device_bits {
                        (flags & NX_DEVICELCTLKEYMASK) != 0
                    } else {
                        (flags & K_CG_EVENT_FLAG_MASK_CONTROL) != 0
                    }
                }
                KeyCode::ControlRight => {
                    if has_device_bits {
                        (flags & NX_DEVICERCTLKEYMASK) != 0
                    } else {
                        (flags & K_CG_EVENT_FLAG_MASK_CONTROL) != 0
                    }
                }
                KeyCode::AltLeft => {
                    if has_device_bits {
                        (flags & NX_DEVICELALTKEYMASK) != 0
                    } else {
                        (flags & K_CG_EVENT_FLAG_MASK_ALTERNATE) != 0
                    }
                }
                KeyCode::AltRight => {
                    if has_device_bits {
                        (flags & NX_DEVICERALTKEYMASK) != 0
                    } else {
                        (flags & K_CG_EVENT_FLAG_MASK_ALTERNATE) != 0
                    }
                }
                KeyCode::MetaLeft => {
                    if has_device_bits {
                        (flags & NX_DEVICELCMDKEYMASK) != 0
                    } else {
                        (flags & K_CG_EVENT_FLAG_MASK_COMMAND) != 0
                    }
                }
                KeyCode::MetaRight => {
                    if has_device_bits {
                        (flags & NX_DEVICERCMDKEYMASK) != 0
                    } else {
                        (flags & K_CG_EVENT_FLAG_MASK_COMMAND) != 0
                    }
                }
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
        *self.state.sub_rem.lock() = (0.0, 0.0);
        let was_captured = self.state.captured.swap(true, Ordering::AcqRel);
        unsafe {
            // Ensure the event tap is actively enabled before trapping local cursor motion.
            let port = self.state.tap_port.load(Ordering::Acquire);
            if !port.is_null() {
                CGEventTapEnable(port, true);
            }
            // Eliminate macOS's default 250ms hardware-event suppression after CGWarpMouseCursorPosition!
            let src = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE);
            if !src.is_null() {
                CGEventSourceSetLocalEventsSuppressionInterval(src, 0.0);
                CFRelease(src);
            }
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
        self.state
            .pb_modified_this_hold
            .store(false, Ordering::Release);
        *self.state.sub_rem.lock() = (0.0, 0.0);
        unsafe {
            let src = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE);
            if !src.is_null() {
                CGEventSourceSetLocalEventsSuppressionInterval(src, 0.0);
                CFRelease(src);
            }
            CGWarpMouseCursorPosition(CGPoint {
                x: return_x as f64,
                y: return_y as f64,
            });
            CGAssociateMouseAndMouseCursorPosition(true);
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

    fn set_snip_hotkey(&self, spec: Option<HotkeySpec>) {
        self.state
            .snip_hotkey_packed
            .store(HotkeySpec::pack(spec), Ordering::Relaxed);
    }

    fn stop(&self) {
        self.state.stopped.store(true, Ordering::Release);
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
    disable_app_nap();
    if !unsafe { AXIsProcessTrusted() } {
        return Err(InputError::PermissionDenied(
            "macOS Accessibility permission is required to capture input".to_string(),
        ));
    }

    let s = get_screen_info();
    let (tx, rx) = mpsc::sync_channel(4096);
    let state = Arc::new(MacCaptureState {
        captured: AtomicBool::new(false),
        stopped: AtomicBool::new(false),
        anchor_x: AtomicI32::new(500),
        anchor_y: AtomicI32::new(500),
        ctrl_down: AtomicBool::new(false),
        alt_down: AtomicBool::new(false),
        shift_down: AtomicBool::new(false),
        meta_down: AtomicBool::new(false),
        snip_hotkey_packed: AtomicU32::new(HotkeySpec::pack(Some(HotkeySpec::default_snip()))),
        connected_edges_mask: AtomicU8::new(0),
        remote_file_dragging: AtomicBool::new(false),
        pb_modified_this_hold: AtomicBool::new(false),
        last_drag_trigger_ms: AtomicU64::new(0),
        last_mouse_event_ms: AtomicU64::new(0),
        vx: AtomicI32::new(s.virtual_x),
        vy: AtomicI32::new(s.virtual_y),
        vw: AtomicI32::new(s.virtual_width.max(1)),
        vh: AtomicI32::new(s.virtual_height.max(1)),
        sub_rem: Mutex::new((0.0, 0.0)),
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
            // Request Input Monitoring access proactively on macOS Sequoia/Sonoma if not yet granted.
            if !CGPreflightListenEventAccess() {
                let _ = CGRequestListenEventAccess();
            }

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

            // Prefer `kCGSessionEventTap` for non-root desktop apps on macOS Sonoma/Sequoia
            // (`kCGHIDEventTap` is restricted/throttled without root privileges).
            let user_info = Arc::as_ptr(&state_thread) as *mut c_void;
            let mut tap = CGEventTapCreate(
                K_CG_SESSION_EVENT_TAP,
                K_CG_HEAD_INSERT_EVENT_TAP,
                K_CG_EVENT_TAP_OPTION_DEFAULT,
                mask,
                event_tap_callback,
                user_info,
            );
            if tap.is_null() {
                tap = CGEventTapCreate(
                    K_CG_HID_EVENT_TAP,
                    K_CG_HEAD_INSERT_EVENT_TAP,
                    K_CG_EVENT_TAP_OPTION_DEFAULT,
                    mask,
                    event_tap_callback,
                    user_info,
                );
            }
            if tap.is_null() {
                let pb_ptr = state_thread.drag_pb.swap(null_mut(), Ordering::AcqRel);
                if !pb_ptr.is_null() {
                    CFRelease(pb_ptr);
                }
                let _ = ready_tx.send(Err("CGEventTapCreate returned null (请同时在「辅助功能」和「输入监控」中授权 CrossLink KVM)".to_string()));
                return;
            }
            state_thread.tap_port.store(tap, Ordering::Release);
            let source = CFMachPortCreateRunLoopSource(null_mut(), tap, 0);
            let rl = CFRunLoopGetCurrent();
            state_thread.run_loop.store(rl, Ordering::Release);
            CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
            CGEventTapEnable(tap, true);

            debug!("macOS Session CGEventTap & drag pasteboard monitor active");
            let _ = ready_tx.send(Ok(()));

            CFRunLoopRun();

            state_thread.tap_port.store(null_mut(), Ordering::Release);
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
        Ok(Ok(())) => {
            // Companion 30ms zero-miss edge & tap self-heal watchdog for macOS Host:
            // 1) Auto-re-enables the CGEventTap if macOS Sequoia throttled or paused it.
            // 2) Emits LocalMouseMove if the cursor rests on a connected edge without fresh tap
            //    events (e.g. Trackpad deceleration or Input Monitoring edge lag), so crossing into
            //    Windows/Linux NEVER silently stalls.
            let wd_state = state.clone();
            let _ = thread::Builder::new()
                .name("crosslink-macos-edge-watchdog".to_string())
                .spawn(move || {
                    let mut last_bounds_refresh = Instant::now();
                    while !wd_state.stopped.load(Ordering::Acquire) {
                        thread::sleep(Duration::from_millis(30));
                        if wd_state.stopped.load(Ordering::Acquire) {
                            break;
                        }
                        unsafe {
                            let port = wd_state.tap_port.load(Ordering::Acquire);
                            if !port.is_null() && !CGEventTapIsEnabled(port) {
                                CGEventTapEnable(port, true);
                            }
                        }
                        if last_bounds_refresh.elapsed() >= Duration::from_secs(3) {
                            last_bounds_refresh = Instant::now();
                            refresh_mac_capture_bounds(&wd_state);
                        }
                        if !wd_state.captured.load(Ordering::Acquire)
                            && wd_state.connected_edges_mask.load(Ordering::Relaxed) != 0
                            && !is_left_button_down()
                        {
                            let now = now_ms();
                            let last_ev = wd_state.last_mouse_event_ms.load(Ordering::Relaxed);
                            if now.saturating_sub(last_ev) >= 25 {
                                let p = MacInjector::current_cursor_pos();
                                let lx = p.x.round() as i32;
                                let ly = p.y.round() as i32;
                                if detect_mac_connected_edge(&wd_state, lx, ly, 2).is_some() {
                                    let _ = wd_state
                                        .tx
                                        .try_send(CapturedEvent::LocalMouseMove { x: lx, y: ly });
                                }
                            }
                        }
                    }
                });
            Ok((Box::new(MacCaptureHandle { state }), rx))
        }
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
    caps_lock_on: AtomicBool,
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
        let mut flags = K_CG_EVENT_FLAG_MASK_NON_COALESCED;
        if keys.contains(&KeyCode::ShiftLeft) {
            flags |= K_CG_EVENT_FLAG_MASK_SHIFT | NX_DEVICELSHIFTKEYMASK;
        }
        if keys.contains(&KeyCode::ShiftRight) {
            flags |= K_CG_EVENT_FLAG_MASK_SHIFT | NX_DEVICERSHIFTKEYMASK;
        }
        if keys.contains(&KeyCode::ControlLeft) {
            flags |= K_CG_EVENT_FLAG_MASK_CONTROL | NX_DEVICELCTLKEYMASK;
        }
        if keys.contains(&KeyCode::ControlRight) {
            flags |= K_CG_EVENT_FLAG_MASK_CONTROL | NX_DEVICERCTLKEYMASK;
        }
        if keys.contains(&KeyCode::AltLeft) {
            flags |= K_CG_EVENT_FLAG_MASK_ALTERNATE | NX_DEVICELALTKEYMASK;
        }
        if keys.contains(&KeyCode::AltRight) {
            flags |= K_CG_EVENT_FLAG_MASK_ALTERNATE | NX_DEVICERALTKEYMASK;
        }
        if keys.contains(&KeyCode::MetaLeft) {
            flags |= K_CG_EVENT_FLAG_MASK_COMMAND | NX_DEVICELCMDKEYMASK;
        }
        if keys.contains(&KeyCode::MetaRight) {
            flags |= K_CG_EVENT_FLAG_MASK_COMMAND | NX_DEVICERCMDKEYMASK;
        }
        if self.caps_lock_on.load(Ordering::Relaxed) {
            flags |= K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT;
        }
        flags
    }

    /// Extra CoreGraphics flags macOS AppKit / Terminal / editors expect on arrows, nav & F-keys.
    fn extra_key_flags(code: KeyCode) -> u64 {
        match code {
            KeyCode::ArrowUp
            | KeyCode::ArrowDown
            | KeyCode::ArrowLeft
            | KeyCode::ArrowRight => {
                K_CG_EVENT_FLAG_MASK_NUMERIC_PAD | K_CG_EVENT_FLAG_MASK_SECONDARY_FN
            }
            KeyCode::F1
            | KeyCode::F2
            | KeyCode::F3
            | KeyCode::F4
            | KeyCode::F5
            | KeyCode::F6
            | KeyCode::F7
            | KeyCode::F8
            | KeyCode::F9
            | KeyCode::F10
            | KeyCode::F11
            | KeyCode::F12
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Delete
            | KeyCode::Insert => K_CG_EVENT_FLAG_MASK_SECONDARY_FN,
            KeyCode::Numpad0
            | KeyCode::Numpad1
            | KeyCode::Numpad2
            | KeyCode::Numpad3
            | KeyCode::Numpad4
            | KeyCode::Numpad5
            | KeyCode::Numpad6
            | KeyCode::Numpad7
            | KeyCode::Numpad8
            | KeyCode::Numpad9
            | KeyCode::NumpadDivide
            | KeyCode::NumpadMultiply
            | KeyCode::NumpadSubtract
            | KeyCode::NumpadAdd
            | KeyCode::NumpadEnter
            | KeyCode::NumpadDecimal => K_CG_EVENT_FLAG_MASK_NUMERIC_PAD,
            _ => 0,
        }
    }

    fn post_flags_changed(vk: u16, flags: u64) {
        unsafe {
            let ev = CGEventCreateKeyboardEvent(null_mut(), vk, true);
            if !ev.is_null() {
                CGEventSetType(ev, K_CG_EVENT_FLAGS_CHANGED);
                CGEventSetFlags(ev, flags);
                CGEventSetIntegerValueField(ev, K_CG_EVENT_SOURCE_USER_DATA, CROSSLINK_INJECTED_TAG);
                CGEventPost(K_CG_HID_EVENT_TAP, ev);
                CFRelease(ev);
            }
        }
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
                // macOS CapsLock is a toggle posted via kCGEventFlagsChanged (powers macOS IME switch!).
                if mapped == KeyCode::CapsLock {
                    if pressed {
                        let next = !self.caps_lock_on.load(Ordering::Relaxed);
                        self.caps_lock_on.store(next, Ordering::Relaxed);
                        let flags = self.active_modifier_flags();
                        Self::post_flags_changed(0x39, flags);
                    }
                    return Ok(());
                }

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
                    if mapped.is_modifier() {
                        // macOS native modifier transitions MUST use kCGEventFlagsChanged so
                        // Cmd+Tab, Cmd+Space, Spotlight, IME, and Option/Shift combos work natively.
                        Self::post_flags_changed(vk, flags);
                    } else {
                        unsafe {
                            Self::post_tagged_with_flags(
                                CGEventCreateKeyboardEvent(null_mut(), vk, pressed),
                                flags | Self::extra_key_flags(mapped),
                            );
                        }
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
        let clear_flags = self.active_modifier_flags();
        for k in keys {
            if let Some(vk) = k.to_macos_keycode() {
                if k.is_modifier() {
                    Self::post_flags_changed(vk, clear_flags);
                } else {
                    unsafe {
                        Self::post_tagged(CGEventCreateKeyboardEvent(null_mut(), vk, false));
                    }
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
    let initial_caps = unsafe {
        (CGEventSourceFlagsState(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE)
            & K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT)
            != 0
    };
    Ok(Box::new(MacInjector {
        pressed_keys: Mutex::new(HashSet::new()),
        pressed_buttons: Mutex::new(HashSet::new()),
        caps_lock_on: AtomicBool::new(initial_caps),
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

struct MacStandaloneState {
    packed: AtomicU32,
    suspended: AtomicBool,
    tap_port: AtomicPtr<c_void>,
    run_loop: AtomicPtr<c_void>,
    on_trigger: Arc<dyn Fn() + Send + Sync>,
}

unsafe extern "C" fn standalone_tap_cb(
    _proxy: CGEventTapProxy,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef {
    let state = &*(user_info as *const MacStandaloneState);
    if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT
        || event_type == K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT
    {
        let port = state.tap_port.load(Ordering::Acquire);
        if !port.is_null() {
            CGEventTapEnable(port, true);
        }
        return event;
    }
    if state.suspended.load(Ordering::Acquire) || event_type != K_CG_EVENT_KEY_DOWN {
        return event;
    }
    if CGEventGetIntegerValueField(event, K_CG_EVENT_SOURCE_USER_DATA) == CROSSLINK_INJECTED_TAG {
        return event;
    }
    let vk = CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) as u16;
    let code = KeyCode::from_macos_keycode(vk);
    if code.is_modifier() {
        return event;
    }
    let flags = CGEventGetFlags(event);
    let ctrl = (flags & K_CG_EVENT_FLAG_MASK_CONTROL) != 0;
    let alt = (flags & K_CG_EVENT_FLAG_MASK_ALTERNATE) != 0;
    let shift = (flags & K_CG_EVENT_FLAG_MASK_SHIFT) != 0;
    let meta = (flags & K_CG_EVENT_FLAG_MASK_COMMAND) != 0;
    if HotkeySpec::matches_packed(
        state.packed.load(Ordering::Relaxed),
        ctrl,
        alt,
        shift,
        meta,
        code,
    ) {
        (state.on_trigger)();
    }
    event
}

pub(crate) struct MacStandaloneHotkey {
    state: Arc<MacStandaloneState>,
}

impl MacStandaloneHotkey {
    pub fn start(spec: Option<HotkeySpec>, on_trigger: Arc<dyn Fn() + Send + Sync>) -> Self {
        let state = Arc::new(MacStandaloneState {
            packed: AtomicU32::new(HotkeySpec::pack(spec)),
            suspended: AtomicBool::new(false),
            tap_port: AtomicPtr::new(null_mut()),
            run_loop: AtomicPtr::new(null_mut()),
            on_trigger,
        });
        let th_state = Arc::clone(&state);
        let _ = thread::Builder::new()
            .name("crosslink-mac-hotkey".into())
            .spawn(move || unsafe {
                if !AXIsProcessTrusted() {
                    return;
                }
                let mask: u64 = 1 << K_CG_EVENT_KEY_DOWN;
                let user_info = Arc::as_ptr(&th_state) as *mut c_void;
                let tap = CGEventTapCreate(
                    K_CG_SESSION_EVENT_TAP,
                    K_CG_HEAD_INSERT_EVENT_TAP,
                    K_CG_EVENT_TAP_OPTION_LISTEN_ONLY,
                    mask,
                    standalone_tap_cb,
                    user_info,
                );
                if tap.is_null() {
                    return;
                }
                let source = CFMachPortCreateRunLoopSource(null(), tap, 0);
                if source.is_null() {
                    CFRelease(tap);
                    return;
                }
                let rl = CFRunLoopGetCurrent();
                th_state.tap_port.store(tap, Ordering::Release);
                th_state.run_loop.store(rl, Ordering::Release);
                CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, true);
                CFRunLoopRun();
                th_state.run_loop.store(null_mut(), Ordering::Release);
                th_state.tap_port.store(null_mut(), Ordering::Release);
                CFRelease(source);
                CFRelease(tap);
            });
        Self { state }
    }

    pub fn set_hotkey(&self, spec: Option<HotkeySpec>) {
        self.state
            .packed
            .store(HotkeySpec::pack(spec), Ordering::Relaxed);
    }

    pub fn set_suspended(&self, suspended: bool) {
        self.state.suspended.store(suspended, Ordering::Release);
    }
}

impl Drop for MacStandaloneHotkey {
    fn drop(&mut self) {
        unsafe {
            let rl = self.state.run_loop.swap(null_mut(), Ordering::AcqRel);
            if !rl.is_null() {
                CFRunLoopStop(rl);
            }
        }
    }
}

// =========================================================================
// Client-Mode Cross-Screen File Drag Watcher (macOS Drag Pasteboard Monitor)
// =========================================================================

struct MacClientDragState {
    edges_mask: AtomicU8,
    suppressed: AtomicBool,
    stopped: AtomicBool,
    vx: AtomicI32,
    vy: AtomicI32,
    vw: AtomicI32,
    vh: AtomicI32,
    pending_probe: Mutex<Option<(Edge, f32)>>,
}

fn detect_mac_client_edge(st: &MacClientDragState, x: i32, y: i32, margin: i32) -> Option<(Edge, f32)> {
    let mask = st.edges_mask.load(Ordering::Relaxed);
    if mask == 0 {
        return None;
    }
    let vx = st.vx.load(Ordering::Relaxed);
    let vy = st.vy.load(Ordering::Relaxed);
    let vw = st.vw.load(Ordering::Relaxed).max(1);
    let vh = st.vh.load(Ordering::Relaxed).max(1);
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

pub(crate) struct MacClientFileDragWatcher {
    state: Arc<MacClientDragState>,
}

impl MacClientFileDragWatcher {
    pub fn start(on_event: Arc<dyn Fn(ClientDragEvent) + Send + Sync>) -> Self {
        let s = get_screen_info();
        let state = Arc::new(MacClientDragState {
            edges_mask: AtomicU8::new(0),
            suppressed: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            vx: AtomicI32::new(s.virtual_x),
            vy: AtomicI32::new(s.virtual_y),
            vw: AtomicI32::new(s.virtual_width.max(1)),
            vh: AtomicI32::new(s.virtual_height.max(1)),
            pending_probe: Mutex::new(None),
        });

        let st = Arc::clone(&state);
        let _ = thread::Builder::new()
            .name("crosslink-mac-client-drag".to_string())
            .spawn(move || unsafe {
                let pb_name = make_cf_string(b"Apple CFPasteboard drag");
                let mut pb: PasteboardRef = null_mut();
                if !pb_name.is_null() {
                    if PasteboardCreate(pb_name, &mut pb) == 0 && !pb.is_null() {
                        let _ = PasteboardSynchronize(pb);
                    }
                    CFRelease(pb_name);
                }
                if pb.is_null() {
                    return;
                }

                let mut was_down = false;
                let mut pb_modified_this_hold = false;
                let mut drag_armed = false;
                let mut last_trigger_ms = 0u64;
                let mut last_bounds = Instant::now();
                let mut last_idle_sync = Instant::now();

                while !st.stopped.load(Ordering::Acquire) {
                    if st.edges_mask.load(Ordering::Relaxed) == 0 {
                        was_down = false;
                        pb_modified_this_hold = false;
                        drag_armed = false;
                        thread::sleep(Duration::from_millis(80));
                        continue;
                    }
                    if last_bounds.elapsed() >= Duration::from_secs(4) {
                        last_bounds = Instant::now();
                        let scr = get_screen_info();
                        st.vx.store(scr.virtual_x, Ordering::Relaxed);
                        st.vy.store(scr.virtual_y, Ordering::Relaxed);
                        st.vw.store(scr.virtual_width.max(1), Ordering::Relaxed);
                        st.vh.store(scr.virtual_height.max(1), Ordering::Relaxed);
                    }

                    let down = is_left_button_down();
                    if !down {
                        if was_down {
                            // Clear baseline right when button releases so next drag is fresh.
                            let _ = PasteboardSynchronize(pb);
                            last_idle_sync = Instant::now();
                            pb_modified_this_hold = false;
                            *st.pending_probe.lock() = None;
                            if drag_armed {
                                drag_armed = false;
                                on_event(ClientDragEvent::LocalLeftButtonUp);
                            }
                        } else if last_idle_sync.elapsed() >= Duration::from_millis(250) {
                            // Keep pasteboard baseline synced while idle so fast Finder drags
                            // (<25ms after mouse down) NEVER have their MODIFIED flag swallowed!
                            let _ = PasteboardSynchronize(pb);
                            last_idle_sync = Instant::now();
                        }
                    } else if !was_down {
                        pb_modified_this_hold = false;
                    }
                    was_down = down;

                    if down && !st.suppressed.load(Ordering::Acquire) {
                        let flags = PasteboardSynchronize(pb);
                        if (flags & K_PASTEBOARD_MODIFIED) != 0 {
                            pb_modified_this_hold = true;
                        }
                        let probed = st.pending_probe.lock().take();
                        let hit = probed.or_else(|| {
                            let p = MacInjector::current_cursor_pos();
                            detect_mac_client_edge(&st, p.x.round() as i32, p.y.round() as i32, 4)
                        });
                        if let Some((edge, normalized_pos)) = hit {
                            if pb_modified_this_hold {
                                let now = now_ms();
                                if now.saturating_sub(last_trigger_ms) >= 350 {
                                    let paths = read_drag_pasteboard_files(pb);
                                    if !paths.is_empty() {
                                        last_trigger_ms = now;
                                        pb_modified_this_hold = false;
                                        drag_armed = true;
                                        debug!(
                                            "macOS Client caught cross-screen file drag on {:?} ({} item(s))",
                                            edge,
                                            paths.len()
                                        );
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
                                        on_event(ClientDragEvent::EdgeFileDragStart {
                                            edge,
                                            normalized_pos,
                                            paths,
                                        });
                                    }
                                }
                            }
                        }
                    }

                    thread::sleep(Duration::from_millis(25));
                }

                CFRelease(pb);
            });

        Self { state }
    }

    pub fn set_connected_edges(&self, edges: [bool; 4]) {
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
        self.state.edges_mask.store(mask, Ordering::Relaxed);
        let s = get_screen_info();
        self.state.vx.store(s.virtual_x, Ordering::Relaxed);
        self.state.vy.store(s.virtual_y, Ordering::Relaxed);
        self.state.vw.store(s.virtual_width.max(1), Ordering::Relaxed);
        self.state.vh.store(s.virtual_height.max(1), Ordering::Relaxed);
    }

    pub fn set_suppressed(&self, suppressed: bool) {
        self.state.suppressed.store(suppressed, Ordering::Release);
    }

    pub fn probe_edge_now(&self, edge: Edge, normalized_pos: f32) {
        *self.state.pending_probe.lock() = Some((edge, normalized_pos));
    }

    pub fn stop(&self) {
        self.state.stopped.store(true, Ordering::Release);
    }
}

impl Drop for MacClientFileDragWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}
