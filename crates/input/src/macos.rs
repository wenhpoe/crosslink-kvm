use crate::{
    edge_entry_coords, maybe_swap_key, CapturedEvent, InputCaptureHandle, InputError,
    InputInjector, PlatformDiagnostics,
};
use crosslink_protocol::{Edge, InputEvent, KeyCode, MonitorRect, MouseButton, OsKind, ScreenInfo};
use libc::c_void;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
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

const CROSSLINK_INJECTED_TAG: i64 = 0x4352_4F53_534C_4B01;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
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
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopCommonModes: CFStringRef;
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
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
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

struct MacCaptureState {
    captured: AtomicBool,
    anchor_x: AtomicI32,
    anchor_y: AtomicI32,
    ctrl_down: AtomicBool,
    alt_down: AtomicBool,
    tap_port: AtomicPtr<c_void>,
    run_loop: AtomicPtr<c_void>,
    tx: SyncSender<CapturedEvent>,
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
        if matches!(
            event_type,
            K_CG_EVENT_MOUSE_MOVED | K_CG_EVENT_LEFT_MOUSE_DRAGGED | K_CG_EVENT_RIGHT_MOUSE_DRAGGED
        ) {
            let loc = CGEventGetLocation(event);
            let _ = state.tx.try_send(CapturedEvent::LocalMouseMove {
                x: loc.x.round() as i32,
                y: loc.y.round() as i32,
            });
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
        K_CG_EVENT_LEFT_MOUSE_DOWN | K_CG_EVENT_LEFT_MOUSE_UP => {
            let _ = state
                .tx
                .try_send(CapturedEvent::RemoteInput(InputEvent::MouseButton {
                    button: MouseButton::Left,
                    pressed: event_type == K_CG_EVENT_LEFT_MOUSE_DOWN,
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
                && code == KeyCode::Escape
                && state.ctrl_down.load(Ordering::Relaxed)
                && state.alt_down.load(Ordering::Relaxed)
            {
                state.captured.store(false, Ordering::Release);
                CGAssociateMouseAndMouseCursorPosition(true);
                CGDisplayShowCursor(CGMainDisplayID());
                let _ = state.tx.try_send(CapturedEvent::EmergencyRelease);
                return null_mut();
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
                    (flags & K_CG_EVENT_FLAG_MASK_SHIFT) != 0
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
        unsafe {
            CGWarpMouseCursorPosition(CGPoint {
                x: anchor_x as f64,
                y: anchor_y as f64,
            });
            CGAssociateMouseAndMouseCursorPosition(false);
            CGDisplayHideCursor(CGMainDisplayID());
        }
        self.state.captured.store(true, Ordering::Release);
    }

    fn exit_remote_mode(&self, return_x: i32, return_y: i32) {
        self.state.captured.store(false, Ordering::Release);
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

    fn stop(&self) {
        self.state.captured.store(false, Ordering::Release);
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

    let (tx, rx) = mpsc::sync_channel(4096);
    let state = Arc::new(MacCaptureState {
        captured: AtomicBool::new(false),
        anchor_x: AtomicI32::new(500),
        anchor_y: AtomicI32::new(500),
        ctrl_down: AtomicBool::new(false),
        alt_down: AtomicBool::new(false),
        tap_port: AtomicPtr::new(null_mut()),
        run_loop: AtomicPtr::new(null_mut()),
        tx,
    });

    let state_thread = state.clone();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();

    thread::Builder::new()
        .name("crosslink-macos-eventtap".to_string())
        .spawn(move || unsafe {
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
                let _ = ready_tx.send(Err("CGEventTapCreate returned null".to_string()));
                return;
            }
            state_thread.tap_port.store(tap, Ordering::Release);
            let source = CFMachPortCreateRunLoopSource(null_mut(), tap, 0);
            let rl = CFRunLoopGetCurrent();
            state_thread.run_loop.store(rl, Ordering::Release);
            CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
            CGEventTapEnable(tap, true);

            debug!("macOS CGEventTap active");
            let _ = ready_tx.send(Ok(()));

            CFRunLoopRun();

            CGEventTapEnable(tap, false);
            CFRelease(source);
            CFRelease(tap);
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

struct MacInjector {
    pressed_keys: Mutex<HashSet<KeyCode>>,
    pressed_buttons: Mutex<HashSet<MouseButton>>,
    click_tracker: Mutex<ClickTracker>,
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
                let screen = get_screen_info();
                let cur = Self::current_cursor_pos();
                let min_x = screen.virtual_x as f64;
                let min_y = screen.virtual_y as f64;
                let max_x = (screen.virtual_x + screen.virtual_width - 1) as f64;
                let max_y = (screen.virtual_y + screen.virtual_height - 1) as f64;
                let pos = CGPoint {
                    x: (cur.x + dx as f64).clamp(min_x, max_x),
                    y: (cur.y + dy as f64).clamp(min_y, max_y),
                };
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
                let screen = get_screen_info();
                let pos = CGPoint {
                    x: screen.virtual_x as f64
                        + (norm_x.clamp(0.0, 1.0) as f64 * screen.virtual_width as f64),
                    y: screen.virtual_y as f64
                        + (norm_y.clamp(0.0, 1.0) as f64 * screen.virtual_height as f64),
                };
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
                let pos = Self::current_cursor_pos();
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
        let screen = get_screen_info();
        let (x, y) = edge_entry_coords(&screen, edge, normalized_pos);
        self.warp_to(x, y)?;
        Ok((x, y))
    }

    fn warp_to(&self, x: i32, y: i32) -> Result<(), InputError> {
        unsafe {
            CGWarpMouseCursorPosition(CGPoint {
                x: x as f64,
                y: y as f64,
            });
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
        let pos = Self::current_cursor_pos();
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
        get_screen_info()
    }
}

pub fn create_injector() -> Result<Box<dyn InputInjector>, InputError> {
    Ok(Box::new(MacInjector {
        pressed_keys: Mutex::new(HashSet::new()),
        pressed_buttons: Mutex::new(HashSet::new()),
        click_tracker: Mutex::new(ClickTracker {
            last_time: None,
            last_pos: CGPoint { x: 0.0, y: 0.0 },
            last_button: None,
            click_count: 1,
        }),
    }))
}
