use crate::{
    desktop_drop_target, edge_entry_coords, maybe_swap_key, shorten_display_path, CapturedEvent,
    GlobalHotkey, HotkeySpec, InputCaptureHandle, InputError, InputInjector, PlatformDiagnostics,
};
use crosslink_protocol::{
    DropTargetInfo, DropTargetKind, Edge, InputEvent, KeyCode, MonitorRect, MouseButton, OsKind,
    ScreenInfo,
};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tracing::{debug, warn};
use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as RandrExt;
use x11rb::protocol::xfixes::ConnectionExt as XFixesExt;
use x11rb::protocol::xproto::{
    ConnectionExt as XprotoExt, EventMask, GrabMode, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT,
    KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as XTestExt;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

fn is_wayland() -> bool {
    std::env::var("XDG_SESSION_TYPE")
        .map(|v| v.eq_ignore_ascii_case("wayland"))
        .unwrap_or(false)
        || std::env::var("WAYLAND_DISPLAY").is_ok()
}

pub fn get_screen_info() -> ScreenInfo {
    if let Ok((conn, screen_num)) = RustConnection::connect(None) {
        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        let vw = screen.width_in_pixels as i32;
        let vh = screen.height_in_pixels as i32;

        let mut monitors = Vec::new();
        if let Ok(cookie) = conn.randr_get_monitors(root, true) {
            if let Ok(reply) = cookie.reply() {
                for m in reply.monitors {
                    monitors.push(MonitorRect {
                        x: m.x as i32,
                        y: m.y as i32,
                        width: (m.width as i32).max(1),
                        height: (m.height as i32).max(1),
                        scale_factor: 1.0,
                        is_primary: m.primary,
                    });
                }
            }
        }
        if monitors.is_empty() {
            monitors.push(MonitorRect {
                x: 0,
                y: 0,
                width: vw.max(1),
                height: vh.max(1),
                scale_factor: 1.0,
                is_primary: true,
            });
        }
        return ScreenInfo {
            virtual_x: 0,
            virtual_y: 0,
            virtual_width: vw.max(1),
            virtual_height: vh.max(1),
            monitors,
        };
    }
    ScreenInfo::default()
}

pub fn check_diagnostics() -> PlatformDiagnostics {
    let wayland = is_wayland();
    let has_x11 = RustConnection::connect(None).is_ok();
    let has_uinput = Path::new("/dev/uinput").exists()
        && OpenOptions::new().write(true).open("/dev/uinput").is_ok();

    let mut warnings = Vec::new();
    let display_server = if wayland {
        "Wayland".to_string()
    } else if has_x11 {
        "X11".to_string()
    } else {
        "Headless / Unknown".to_string()
    };

    if wayland && !has_uinput {
        warnings.push(
            "Wayland 环境下作为被控端需要 /dev/uinput 写权限（请将用户加入 input 组并配置 udev 规则）。"
                .to_string(),
        );
    }
    if wayland && !has_x11 {
        warnings.push(
            "Wayland 原生全局捕获需桌面支持 XDG InputCapture Portal 或通过 XWayland/X11 会话运行。"
                .to_string(),
        );
    }

    PlatformDiagnostics {
        os: OsKind::Linux,
        display_server,
        capture_ready: has_x11,
        inject_ready: has_uinput || has_x11,
        is_elevated: false,
        warnings,
    }
}

struct LinuxCaptureState {
    captured: AtomicBool,
    desired_captured: AtomicBool,
    anchor_x: AtomicI32,
    anchor_y: AtomicI32,
    return_x: AtomicI32,
    return_y: AtomicI32,
    return_pending: AtomicBool,
    running: AtomicBool,
    snip_hotkey_packed: AtomicU32,
}

struct LinuxCaptureHandle {
    state: Arc<LinuxCaptureState>,
}

impl InputCaptureHandle for LinuxCaptureHandle {
    fn enter_remote_mode(&self, anchor_x: i32, anchor_y: i32) {
        self.state.anchor_x.store(anchor_x, Ordering::Relaxed);
        self.state.anchor_y.store(anchor_y, Ordering::Relaxed);
        self.state.desired_captured.store(true, Ordering::Release);
    }

    fn exit_remote_mode(&self, return_x: i32, return_y: i32) {
        self.state.return_x.store(return_x, Ordering::Relaxed);
        self.state.return_y.store(return_y, Ordering::Relaxed);
        self.state.return_pending.store(true, Ordering::Release);
        self.state.desired_captured.store(false, Ordering::Release);
    }

    fn is_remote_captured(&self) -> bool {
        self.state.captured.load(Ordering::Acquire)
    }

    fn set_snip_hotkey(&self, spec: Option<HotkeySpec>) {
        self.state
            .snip_hotkey_packed
            .store(HotkeySpec::pack(spec), Ordering::Relaxed);
    }

    fn stop(&self) {
        self.state.desired_captured.store(false, Ordering::Release);
        self.state.running.store(false, Ordering::Release);
    }
}

impl Drop for LinuxCaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn start_capture() -> Result<(Box<dyn InputCaptureHandle>, Receiver<CapturedEvent>), InputError> {
    let (conn, screen_num) = RustConnection::connect(None).map_err(|e| {
        InputError::CaptureInit(format!("Unable to connect to X11 display for capture: {e}"))
    })?;
    let root = conn.setup().roots[screen_num].root;

    let (tx, rx) = mpsc::sync_channel(4096);
    let state = Arc::new(LinuxCaptureState {
        captured: AtomicBool::new(false),
        desired_captured: AtomicBool::new(false),
        anchor_x: AtomicI32::new(500),
        anchor_y: AtomicI32::new(500),
        return_x: AtomicI32::new(500),
        return_y: AtomicI32::new(500),
        return_pending: AtomicBool::new(false),
        running: AtomicBool::new(true),
        snip_hotkey_packed: AtomicU32::new(HotkeySpec::pack(Some(HotkeySpec::default_snip()))),
    });

    let st = state.clone();
    thread::Builder::new()
        .name("crosslink-x11-capture".to_string())
        .spawn(move || {
            let mut ctrl_down = false;
            let mut alt_down = false;
            let mut shift_down = false;
            let mut meta_down = false;

            while st.running.load(Ordering::Acquire) {
                let want = st.desired_captured.load(Ordering::Acquire);
                let cur = st.captured.load(Ordering::Acquire);

                if want && !cur {
                    let ax = st.anchor_x.load(Ordering::Relaxed) as i16;
                    let ay = st.anchor_y.load(Ordering::Relaxed) as i16;
                    let mask = EventMask::POINTER_MOTION
                        | EventMask::BUTTON_PRESS
                        | EventMask::BUTTON_RELEASE;
                    let _ = conn.grab_pointer(
                        false,
                        root,
                        mask,
                        GrabMode::ASYNC,
                        GrabMode::ASYNC,
                        root,
                        0u32,
                        x11rb::CURRENT_TIME,
                    );
                    let _ = conn.grab_keyboard(
                        false,
                        root,
                        x11rb::CURRENT_TIME,
                        GrabMode::ASYNC,
                        GrabMode::ASYNC,
                    );
                    let _ = conn.xfixes_hide_cursor(root);
                    let _ = conn.warp_pointer(0u32, root, 0, 0, 0, 0, ax, ay);
                    let _ = conn.flush();
                    st.captured.store(true, Ordering::Release);
                    debug!("X11 grab active");
                } else if !want && cur {
                    let _ = conn.ungrab_pointer(x11rb::CURRENT_TIME);
                    let _ = conn.ungrab_keyboard(x11rb::CURRENT_TIME);
                    let _ = conn.xfixes_show_cursor(root);
                    if st.return_pending.swap(false, Ordering::AcqRel) {
                        let rx = st.return_x.load(Ordering::Relaxed) as i16;
                        let ry = st.return_y.load(Ordering::Relaxed) as i16;
                        let _ = conn.warp_pointer(0u32, root, 0, 0, 0, 0, rx, ry);
                    }
                    let _ = conn.flush();
                    st.captured.store(false, Ordering::Release);
                    debug!("X11 grab released");
                }

                if st.captured.load(Ordering::Acquire) {
                    while let Ok(Some(ev)) = conn.poll_for_event() {
                        match ev {
                            Event::MotionNotify(m) => {
                                let ax = st.anchor_x.load(Ordering::Relaxed);
                                let ay = st.anchor_y.load(Ordering::Relaxed);
                                let dx = m.root_x as i32 - ax;
                                let dy = m.root_y as i32 - ay;
                                if dx != 0 || dy != 0 {
                                    let _ = tx.try_send(CapturedEvent::RemoteInput(
                                        InputEvent::MouseMoveRel { dx, dy },
                                    ));
                                    let _ = conn.warp_pointer(
                                        0u32,
                                        root,
                                        0,
                                        0,
                                        0,
                                        0,
                                        ax as i16,
                                        ay as i16,
                                    );
                                    let _ = conn.flush();
                                }
                            }
                            Event::ButtonPress(b) | Event::ButtonRelease(b) => {
                                let pressed = matches!(ev, Event::ButtonPress(_));
                                match b.detail {
                                    1 => {
                                        let _ = tx.try_send(CapturedEvent::RemoteInput(
                                            InputEvent::MouseButton {
                                                button: MouseButton::Left,
                                                pressed,
                                            },
                                        ));
                                    }
                                    2 => {
                                        let _ = tx.try_send(CapturedEvent::RemoteInput(
                                            InputEvent::MouseButton {
                                                button: MouseButton::Middle,
                                                pressed,
                                            },
                                        ));
                                    }
                                    3 => {
                                        let _ = tx.try_send(CapturedEvent::RemoteInput(
                                            InputEvent::MouseButton {
                                                button: MouseButton::Right,
                                                pressed,
                                            },
                                        ));
                                    }
                                    4 if pressed => {
                                        let _ = tx.try_send(CapturedEvent::RemoteInput(
                                            InputEvent::MouseWheel { dx: 0, dy: 120 },
                                        ));
                                    }
                                    5 if pressed => {
                                        let _ = tx.try_send(CapturedEvent::RemoteInput(
                                            InputEvent::MouseWheel { dx: 0, dy: -120 },
                                        ));
                                    }
                                    6 if pressed => {
                                        let _ = tx.try_send(CapturedEvent::RemoteInput(
                                            InputEvent::MouseWheel { dx: -120, dy: 0 },
                                        ));
                                    }
                                    7 if pressed => {
                                        let _ = tx.try_send(CapturedEvent::RemoteInput(
                                            InputEvent::MouseWheel { dx: 120, dy: 0 },
                                        ));
                                    }
                                    8 => {
                                        let _ = tx.try_send(CapturedEvent::RemoteInput(
                                            InputEvent::MouseButton {
                                                button: MouseButton::Back,
                                                pressed,
                                            },
                                        ));
                                    }
                                    9 => {
                                        let _ = tx.try_send(CapturedEvent::RemoteInput(
                                            InputEvent::MouseButton {
                                                button: MouseButton::Forward,
                                                pressed,
                                            },
                                        ));
                                    }
                                    _ => {}
                                }
                            }
                            Event::KeyPress(k) | Event::KeyRelease(k) => {
                                let pressed = matches!(ev, Event::KeyPress(_));
                                let evdev = (k.detail as u16).saturating_sub(8);
                                let code = KeyCode::from_linux_evdev(evdev);
                                match code {
                                    KeyCode::ControlLeft | KeyCode::ControlRight => {
                                        ctrl_down = pressed;
                                    }
                                    KeyCode::AltLeft | KeyCode::AltRight => {
                                        alt_down = pressed;
                                    }
                                    KeyCode::ShiftLeft | KeyCode::ShiftRight => {
                                        shift_down = pressed;
                                    }
                                    KeyCode::MetaLeft | KeyCode::MetaRight => {
                                        meta_down = pressed;
                                    }
                                    _ => {}
                                }
                                if pressed
                                    && !code.is_modifier()
                                    && HotkeySpec::matches_packed(
                                        st.snip_hotkey_packed.load(Ordering::Relaxed),
                                        ctrl_down,
                                        alt_down,
                                        shift_down,
                                        meta_down,
                                        code,
                                    )
                                {
                                    let _ = tx.try_send(CapturedEvent::HotkeyTriggered(
                                        GlobalHotkey::TriggerSnip,
                                    ));
                                    continue;
                                }
                                if pressed && ctrl_down && alt_down {
                                    match code {
                                        KeyCode::Escape => {
                                            st.desired_captured.store(false, Ordering::Release);
                                            let _ = tx.try_send(CapturedEvent::EmergencyRelease);
                                            continue;
                                        }
                                        KeyCode::KeyV => {
                                            let _ = tx.try_send(CapturedEvent::HotkeyTriggered(
                                                GlobalHotkey::OpenClipboardVault,
                                            ));
                                            continue;
                                        }
                                        KeyCode::KeyB => {
                                            let _ = tx.try_send(CapturedEvent::HotkeyTriggered(
                                                GlobalHotkey::HandoffBeam,
                                            ));
                                            continue;
                                        }
                                        KeyCode::KeyF => {
                                            let _ = tx.try_send(CapturedEvent::HotkeyTriggered(
                                                GlobalHotkey::FindCursorSonar,
                                            ));
                                            continue;
                                        }
                                        KeyCode::KeyL => {
                                            let _ = tx.try_send(CapturedEvent::HotkeyTriggered(
                                                GlobalHotkey::SyncLockAll,
                                            ));
                                            continue;
                                        }
                                        _ => {}
                                    }
                                }
                                let _ = tx.try_send(CapturedEvent::RemoteInput(InputEvent::Key {
                                    code,
                                    pressed,
                                }));
                            }
                            _ => {}
                        }
                    }
                    thread::sleep(Duration::from_millis(2));
                } else {
                    if let Ok(cookie) = conn.query_pointer(root) {
                        if let Ok(reply) = cookie.reply() {
                            let _ = tx.try_send(CapturedEvent::LocalMouseMove {
                                x: reply.root_x as i32,
                                y: reply.root_y as i32,
                            });
                        }
                    }
                    thread::sleep(Duration::from_millis(8));
                }
            }

            if st.captured.load(Ordering::Acquire) {
                let _ = conn.ungrab_pointer(x11rb::CURRENT_TIME);
                let _ = conn.ungrab_keyboard(x11rb::CURRENT_TIME);
                let _ = conn.xfixes_show_cursor(root);
                let _ = conn.flush();
            }
        })
        .map_err(|e| InputError::CaptureInit(e.to_string()))?;

    Ok((Box::new(LinuxCaptureHandle { state }), rx))
}

// =========================================================================
// Linux Injectors: XTest (X11) + /dev/uinput (Wayland & X11 universal)
// =========================================================================

struct X11Injector {
    conn: RustConnection,
    root: u32,
    pressed_keys: Mutex<HashSet<KeyCode>>,
    pressed_buttons: Mutex<HashSet<MouseButton>>,
}

impl X11Injector {
    fn new() -> Result<Self, InputError> {
        let (conn, screen_num) = RustConnection::connect(None)
            .map_err(|e| InputError::InjectFailed(format!("X11 connect failed: {e}")))?;
        let root = conn.setup().roots[screen_num].root;
        Ok(Self {
            conn,
            root,
            pressed_keys: Mutex::new(HashSet::new()),
            pressed_buttons: Mutex::new(HashSet::new()),
        })
    }

    fn button_code(button: MouseButton) -> u8 {
        match button {
            MouseButton::Left => 1,
            MouseButton::Middle => 2,
            MouseButton::Right => 3,
            MouseButton::Back => 8,
            MouseButton::Forward => 9,
        }
    }
}

impl InputInjector for X11Injector {
    fn inject(&self, event: InputEvent, swap_ctrl_meta: bool) -> Result<(), InputError> {
        match event {
            InputEvent::MouseMoveRel { dx, dy } => {
                // detail=1 means relative motion in XTest
                let _ = self.conn.xtest_fake_input(
                    MOTION_NOTIFY_EVENT,
                    1,
                    0,
                    self.root,
                    dx as i16,
                    dy as i16,
                    0,
                );
                let _ = self.conn.flush();
                Ok(())
            }
            InputEvent::MouseMoveAbs { norm_x, norm_y } => {
                let screen = get_screen_info();
                let x = screen.virtual_x + (norm_x.clamp(0.0, 1.0) * screen.virtual_width as f32) as i32;
                let y = screen.virtual_y + (norm_y.clamp(0.0, 1.0) * screen.virtual_height as f32) as i32;
                let _ = self.conn.xtest_fake_input(
                    MOTION_NOTIFY_EVENT,
                    0,
                    0,
                    self.root,
                    x as i16,
                    y as i16,
                    0,
                );
                let _ = self.conn.flush();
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
                let ty = if pressed {
                    BUTTON_PRESS_EVENT
                } else {
                    BUTTON_RELEASE_EVENT
                };
                let _ = self.conn.xtest_fake_input(
                    ty,
                    Self::button_code(button),
                    0,
                    self.root,
                    0,
                    0,
                    0,
                );
                let _ = self.conn.flush();
                Ok(())
            }
            InputEvent::MouseWheel { dx, dy } => {
                let clicks_y = (dy / 120).clamp(-10, 10);
                if clicks_y != 0 {
                    let btn = if clicks_y > 0 { 4u8 } else { 5u8 };
                    for _ in 0..clicks_y.abs() {
                        let _ = self.conn.xtest_fake_input(BUTTON_PRESS_EVENT, btn, 0, self.root, 0, 0, 0);
                        let _ = self.conn.xtest_fake_input(BUTTON_RELEASE_EVENT, btn, 0, self.root, 0, 0, 0);
                    }
                }
                let clicks_x = (dx / 120).clamp(-10, 10);
                if clicks_x != 0 {
                    let btn = if clicks_x > 0 { 7u8 } else { 6u8 };
                    for _ in 0..clicks_x.abs() {
                        let _ = self.conn.xtest_fake_input(BUTTON_PRESS_EVENT, btn, 0, self.root, 0, 0, 0);
                        let _ = self.conn.xtest_fake_input(BUTTON_RELEASE_EVENT, btn, 0, self.root, 0, 0, 0);
                    }
                }
                let _ = self.conn.flush();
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
                if let Some(evdev) = mapped.to_linux_evdev() {
                    let x11_code = (evdev + 8) as u8;
                    let ty = if pressed {
                        KEY_PRESS_EVENT
                    } else {
                        KEY_RELEASE_EVENT
                    };
                    let _ = self
                        .conn
                        .xtest_fake_input(ty, x11_code, 0, self.root, 0, 0, 0);
                    let _ = self.conn.flush();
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
        let _ = self
            .conn
            .warp_pointer(0u32, self.root, 0, 0, 0, 0, x as i16, y as i16);
        let _ = self.conn.flush();
        Ok(())
    }

    fn release_all(&self) -> Result<(), InputError> {
        let keys: Vec<KeyCode> = self.pressed_keys.lock().drain().collect();
        for k in keys {
            if let Some(evdev) = k.to_linux_evdev() {
                let _ = self.conn.xtest_fake_input(
                    KEY_RELEASE_EVENT,
                    (evdev + 8) as u8,
                    0,
                    self.root,
                    0,
                    0,
                    0,
                );
            }
        }
        let buttons: Vec<MouseButton> = self.pressed_buttons.lock().drain().collect();
        for b in buttons {
            let _ = self.conn.xtest_fake_input(
                BUTTON_RELEASE_EVENT,
                Self::button_code(b),
                0,
                self.root,
                0,
                0,
                0,
            );
        }
        let _ = self.conn.flush();
        Ok(())
    }

    fn screen_info(&self) -> ScreenInfo {
        get_screen_info()
    }
}

// Pure-Rust Linux kernel /dev/uinput virtual keyboard + mouse (works on Wayland & X11!)
const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const SYN_REPORT: u16 = 0x00;
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const BTN_SIDE: u16 = 0x113;
const BTN_EXTRA: u16 = 0x114;

const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_DEV_SETUP: libc::c_ulong = 0x405C_5503;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputEventRaw {
    time: libc::timeval,
    r#type: u16,
    code: u16,
    value: i32,
}

struct UinputInjector {
    file: Mutex<File>,
    pressed_keys: Mutex<HashSet<KeyCode>>,
    pressed_buttons: Mutex<HashSet<MouseButton>>,
}

impl UinputInjector {
    fn new() -> Result<Self, InputError> {
        let file = OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .map_err(|e| InputError::PermissionDenied(format!("/dev/uinput: {e}")))?;
        let fd = file.as_raw_fd();

        unsafe {
            libc::ioctl(fd, UI_SET_EVBIT as _, EV_KEY as libc::c_int);
            libc::ioctl(fd, UI_SET_EVBIT as _, EV_REL as libc::c_int);
            for rel in [REL_X, REL_Y, REL_WHEEL, REL_HWHEEL] {
                libc::ioctl(fd, UI_SET_RELBIT as _, rel as libc::c_int);
            }
            for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, BTN_SIDE, BTN_EXTRA] {
                libc::ioctl(fd, UI_SET_KEYBIT as _, btn as libc::c_int);
            }
            for code in 1u16..=248u16 {
                libc::ioctl(fd, UI_SET_KEYBIT as _, code as libc::c_int);
            }

            let mut name = [0u8; 80];
            let label = b"CrossLink Virtual Input";
            name[..label.len()].copy_from_slice(label);
            let setup = UinputSetup {
                id: InputId {
                    bustype: 0x06, // BUS_VIRTUAL
                    vendor: 0x1234,
                    product: 0x5678,
                    version: 1,
                },
                name,
                ff_effects_max: 0,
            };
            if libc::ioctl(fd, UI_DEV_SETUP as _, &setup) < 0 {
                return Err(InputError::InjectFailed("UI_DEV_SETUP failed".into()));
            }
            if libc::ioctl(fd, UI_DEV_CREATE as _) < 0 {
                return Err(InputError::InjectFailed("UI_DEV_CREATE failed".into()));
            }
        }

        Ok(Self {
            file: Mutex::new(file),
            pressed_keys: Mutex::new(HashSet::new()),
            pressed_buttons: Mutex::new(HashSet::new()),
        })
    }

    fn write_ev(&self, ty: u16, code: u16, value: i32) {
        let ev = InputEventRaw {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            r#type: ty,
            code,
            value,
        };
        let syn = InputEventRaw {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            r#type: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        };
        let mut f = self.file.lock();
        unsafe {
            let b1 = std::slice::from_raw_parts(
                (&ev as *const InputEventRaw) as *const u8,
                std::mem::size_of::<InputEventRaw>(),
            );
            let b2 = std::slice::from_raw_parts(
                (&syn as *const InputEventRaw) as *const u8,
                std::mem::size_of::<InputEventRaw>(),
            );
            let _ = f.write_all(b1);
            let _ = f.write_all(b2);
        }
    }

    fn btn_code(b: MouseButton) -> u16 {
        match b {
            MouseButton::Left => BTN_LEFT,
            MouseButton::Right => BTN_RIGHT,
            MouseButton::Middle => BTN_MIDDLE,
            MouseButton::Back => BTN_SIDE,
            MouseButton::Forward => BTN_EXTRA,
        }
    }
}

impl Drop for UinputInjector {
    fn drop(&mut self) {
        let f = self.file.lock();
        unsafe {
            libc::ioctl(f.as_raw_fd(), UI_DEV_DESTROY as _);
        }
    }
}

impl InputInjector for UinputInjector {
    fn inject(&self, event: InputEvent, swap_ctrl_meta: bool) -> Result<(), InputError> {
        match event {
            InputEvent::MouseMoveRel { dx, dy } => {
                if dx != 0 {
                    self.write_ev(EV_REL, REL_X, dx);
                }
                if dy != 0 {
                    self.write_ev(EV_REL, REL_Y, dy);
                }
                Ok(())
            }
            InputEvent::MouseMoveAbs { .. } => Ok(()),
            InputEvent::MouseButton { button, pressed } => {
                {
                    let mut g = self.pressed_buttons.lock();
                    if pressed {
                        g.insert(button);
                    } else {
                        g.remove(&button);
                    }
                }
                self.write_ev(EV_KEY, Self::btn_code(button), if pressed { 1 } else { 0 });
                Ok(())
            }
            InputEvent::MouseWheel { dx, dy } => {
                if dy != 0 {
                    self.write_ev(EV_REL, REL_WHEEL, (dy / 120).clamp(-10, 10));
                }
                if dx != 0 {
                    self.write_ev(EV_REL, REL_HWHEEL, (dx / 120).clamp(-10, 10));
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
                if let Some(evdev) = mapped.to_linux_evdev() {
                    self.write_ev(EV_KEY, evdev, if pressed { 1 } else { 0 });
                }
                Ok(())
            }
            InputEvent::ReleaseAll => self.release_all(),
        }
    }

    fn warp_to_edge(&self, edge: Edge, normalized_pos: f32) -> Result<(i32, i32), InputError> {
        let screen = get_screen_info();
        Ok(edge_entry_coords(&screen, edge, normalized_pos))
    }

    fn warp_to(&self, _x: i32, _y: i32) -> Result<(), InputError> {
        Ok(())
    }

    fn release_all(&self) -> Result<(), InputError> {
        let keys: Vec<KeyCode> = self.pressed_keys.lock().drain().collect();
        for k in keys {
            if let Some(evdev) = k.to_linux_evdev() {
                self.write_ev(EV_KEY, evdev, 0);
            }
        }
        let buttons: Vec<MouseButton> = self.pressed_buttons.lock().drain().collect();
        for b in buttons {
            self.write_ev(EV_KEY, Self::btn_code(b), 0);
        }
        Ok(())
    }

    fn screen_info(&self) -> ScreenInfo {
        get_screen_info()
    }
}

pub fn create_injector() -> Result<Box<dyn InputInjector>, InputError> {
    if is_wayland() {
        match UinputInjector::new() {
            Ok(inj) => return Ok(Box::new(inj)),
            Err(err) => {
                warn!("Wayland uinput unavailable ({err}); falling back to X11 XTest if XWayland is present");
            }
        }
    }
    match X11Injector::new() {
        Ok(inj) => Ok(Box::new(inj)),
        Err(x11_err) => UinputInjector::new()
            .map(|u| Box::new(u) as Box<dyn InputInjector>)
            .map_err(|_| x11_err),
    }
}

fn x11_window_string_prop(conn: &RustConnection, win: u32, atom: u32) -> Option<String> {
    let reply = conn
        .get_property(false, win, atom, x11rb::protocol::xproto::AtomEnum::ANY, 0, 1024)
        .ok()?
        .reply()
        .ok()?;
    if reply.value.is_empty() {
        return None;
    }
    let s = String::from_utf8_lossy(&reply.value)
        .trim_matches('\0')
        .to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

pub fn probe_drop_target_at_cursor() -> DropTargetInfo {
    if let Ok((conn, screen_num)) = RustConnection::connect(None) {
        let root = conn.setup().roots[screen_num].root;
        if let Ok(cookie) = conn.query_pointer(root) {
            if let Ok(reply) = cookie.reply() {
                let child = reply.child;
                if child == 0 {
                    return desktop_drop_target("Desktop");
                }
                let net_wm_name = conn
                    .intern_atom(false, b"_NET_WM_NAME")
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| r.atom);
                let title = net_wm_name
                    .and_then(|a| x11_window_string_prop(&conn, child, a))
                    .or_else(|| {
                        x11_window_string_prop(
                            &conn,
                            child,
                            u32::from(x11rb::protocol::xproto::AtomEnum::WM_NAME),
                        )
                    })
                    .unwrap_or_default();
                let wm_class = x11_window_string_prop(
                    &conn,
                    child,
                    u32::from(x11rb::protocol::xproto::AtomEnum::WM_CLASS),
                )
                .unwrap_or_default();
                let cls_lower = wm_class.to_lowercase();

                if cls_lower.contains("xfdesktop")
                    || cls_lower.contains("nautilus-desktop")
                    || cls_lower.contains("nemo-desktop")
                    || (cls_lower.contains("plasmashell") && title.to_lowercase().contains("desktop"))
                {
                    return desktop_drop_target("Desktop");
                }

                let is_fm = cls_lower.contains("nautilus")
                    || cls_lower.contains("dolphin")
                    || cls_lower.contains("thunar")
                    || cls_lower.contains("nemo")
                    || cls_lower.contains("pcmanfm")
                    || cls_lower.contains("caja");
                if is_fm && !title.is_empty() {
                    let candidate_str = title
                        .split(" — ")
                        .next()
                        .unwrap_or(&title)
                        .split(" - ")
                        .next()
                        .unwrap_or(&title)
                        .trim();
                    let expanded = if let Some(rest) = candidate_str.strip_prefix("~/") {
                        dirs::home_dir().map(|h| h.join(rest))
                    } else if candidate_str == "~" {
                        dirs::home_dir()
                    } else if candidate_str.starts_with('/') {
                        Some(PathBuf::from(candidate_str))
                    } else {
                        None
                    };
                    if let Some(dir) = expanded {
                        if dir.is_dir() {
                            return DropTargetInfo {
                                kind: DropTargetKind::Directory,
                                display_label: shorten_display_path(&dir),
                                directory_path: Some(dir.to_string_lossy().to_string()),
                                app_name: wm_class,
                            };
                        }
                    }
                }

                let label = if !title.is_empty() {
                    if title.chars().count() > 26 {
                        format!("{}…", title.chars().take(25).collect::<String>())
                    } else {
                        title.clone()
                    }
                } else if !wm_class.is_empty() {
                    wm_class.clone()
                } else {
                    "当前窗口".to_string()
                };

                return DropTargetInfo {
                    kind: DropTargetKind::AppWindow,
                    directory_path: None,
                    display_label: label,
                    app_name: wm_class,
                };
            }
        }
    }
    DropTargetInfo::default()
}

pub fn is_cursor_over_desktop() -> bool {
    probe_drop_target_at_cursor().kind == DropTargetKind::Desktop
}

pub fn focus_window_under_cursor() {
    if let Ok((conn, screen_num)) = RustConnection::connect(None) {
        let root = conn.setup().roots[screen_num].root;
        if let Ok(cookie) = conn.query_pointer(root) {
            if let Ok(reply) = cookie.reply() {
                if reply.child != 0 {
                    let _ = conn.set_input_focus(
                        x11rb::protocol::xproto::InputFocus::POINTER_ROOT,
                        reply.child,
                        x11rb::CURRENT_TIME,
                    );
                    let _ = conn.flush();
                }
            }
        }
    }
}

pub fn is_foreground_fullscreen() -> bool {
    false
}

pub fn get_cursor_position() -> (i32, i32) {
    if let Ok((conn, screen_num)) = RustConnection::connect(None) {
        let root = conn.setup().roots[screen_num].root;
        if let Ok(cookie) = conn.query_pointer(root) {
            if let Ok(reply) = cookie.reply() {
                return (reply.root_x as i32, reply.root_y as i32);
            }
        }
    }
    (0, 0)
}

pub fn is_left_button_down() -> bool {
    if let Ok((conn, screen_num)) = RustConnection::connect(None) {
        let root = conn.setup().roots[screen_num].root;
        if let Ok(cookie) = conn.query_pointer(root) {
            if let Ok(reply) = cookie.reply() {
                return (u16::from(reply.mask) & 0x0100) != 0;
            }
        }
    }
    false
}

pub fn lock_workstation() -> Result<(), InputError> {
    if std::process::Command::new("loginctl")
        .arg("lock-session")
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        return Ok(());
    }
    let _ = std::process::Command::new("xdg-screensaver")
        .arg("lock")
        .spawn();
    Ok(())
}

pub fn capture_active_browser_url() -> Option<(crosslink_protocol::HandoffKind, String)> {
    None
}

pub fn open_url_in_default_browser(url: &str) -> Result<(), InputError> {
    std::process::Command::new("xdg-open")
        .arg(url)
        .spawn()
        .map_err(|e| InputError::InjectFailed(format!("xdg-open failed: {e}")))?;
    Ok(())
}

pub fn open_accessibility_settings() {}

pub fn repair_accessibility_permissions(_force_resign: bool) -> Result<String, InputError> {
    Ok("当前系统无需修复 macOS 辅助功能权限。".to_string())
}
