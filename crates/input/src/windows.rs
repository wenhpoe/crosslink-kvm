use crate::{
    edge_entry_coords, maybe_swap_key, CapturedEvent, InputCaptureHandle, InputError,
    InputInjector, PlatformDiagnostics,
};
use crosslink_protocol::{Edge, InputEvent, KeyCode, MonitorRect, MouseButton, OsKind, ScreenInfo};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{debug, warn};
use windows_sys::Win32::Foundation::{BOOL, LPARAM, LRESULT, POINT, RECT, TRUE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics,
    PostThreadMessageW, SetCursorPos, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
    HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLMHF_INJECTED, MSLLHOOKSTRUCT,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP, XBUTTON1, XBUTTON2,
};

const MONITORINFOF_PRIMARY_FLAG: u32 = 1;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

unsafe extern "system" fn monitor_enum_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = &mut *(lparam as *mut Vec<MonitorRect>);
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(hmonitor, &mut info) != 0 {
        let r = info.rcMonitor;
        list.push(MonitorRect {
            x: r.left,
            y: r.top,
            width: (r.right - r.left).max(1),
            height: (r.bottom - r.top).max(1),
            scale_factor: 1.0,
            is_primary: (info.dwFlags & MONITORINFOF_PRIMARY_FLAG) != 0,
        });
    }
    TRUE
}

pub fn get_screen_info() -> ScreenInfo {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);

        let mut monitors = Vec::new();
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(monitor_enum_proc),
            (&mut monitors as *mut Vec<MonitorRect>) as LPARAM,
        );

        if vw <= 0 || vh <= 0 {
            return ScreenInfo::default();
        }
        if monitors.is_empty() {
            monitors.push(MonitorRect {
                x: vx,
                y: vy,
                width: vw,
                height: vh,
                scale_factor: 1.0,
                is_primary: true,
            });
        }

        ScreenInfo {
            virtual_x: vx,
            virtual_y: vy,
            virtual_width: vw,
            virtual_height: vh,
            monitors,
        }
    }
}

pub fn check_diagnostics() -> PlatformDiagnostics {
    PlatformDiagnostics {
        os: OsKind::Windows,
        display_server: "Win32 Desktop".to_string(),
        capture_ready: true,
        inject_ready: true,
        warnings: vec![
            "提示：如需在被控端操作管理员权限窗口（如任务管理器、UAC），请以管理员身份运行 CrossLink。"
                .to_string(),
        ],
    }
}

struct HookSharedState {
    captured: AtomicBool,
    anchor_x: AtomicI32,
    anchor_y: AtomicI32,
    capture_entered_ms: AtomicU64,
    ctrl_down: AtomicBool,
    alt_down: AtomicBool,
    tx: Mutex<Option<SyncSender<CapturedEvent>>>,
}

static HOOK_STATE: OnceLock<Arc<HookSharedState>> = OnceLock::new();

fn shared_hook_state() -> &'static Arc<HookSharedState> {
    HOOK_STATE.get_or_init(|| {
        Arc::new(HookSharedState {
            captured: AtomicBool::new(false),
            anchor_x: AtomicI32::new(500),
            anchor_y: AtomicI32::new(500),
            capture_entered_ms: AtomicU64::new(0),
            ctrl_down: AtomicBool::new(false),
            alt_down: AtomicBool::new(false),
            tx: Mutex::new(None),
        })
    })
}

fn emit_event(evt: CapturedEvent) {
    if let Some(guard) = shared_hook_state().tx.try_lock() {
        if let Some(tx) = guard.as_ref() {
            let _ = tx.try_send(evt);
        }
    }
}

unsafe extern "system" fn low_level_mouse_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code >= 0 {
        let info = &*(l_param as *const MSLLHOOKSTRUCT);
        // Never intercept our own injected events.
        if (info.flags & LLMHF_INJECTED) != 0 {
            return CallNextHookEx(null_mut(), n_code, w_param, l_param);
        }

        let state = shared_hook_state();
        let captured = state.captured.load(Ordering::Acquire);
        let msg = w_param as u32;

        if !captured {
            if msg == WM_MOUSEMOVE {
                emit_event(CapturedEvent::LocalMouseMove {
                    x: info.pt.x,
                    y: info.pt.y,
                });
            }
            return CallNextHookEx(null_mut(), n_code, w_param, l_param);
        }

        // Captured remote mode: forward event and swallow local delivery.
        match msg {
            WM_MOUSEMOVE => {
                let ax = state.anchor_x.load(Ordering::Relaxed);
                let ay = state.anchor_y.load(Ordering::Relaxed);
                let dx = info.pt.x - ax;
                let dy = info.pt.y - ay;

                // Filter out any single huge jump caused by pre-warp queued cursor coordinates.
                let elapsed = now_ms().saturating_sub(state.capture_entered_ms.load(Ordering::Relaxed));
                if elapsed < 50 && (dx.abs() > 240 || dy.abs() > 240) {
                    return 1;
                }

                if dx != 0 || dy != 0 {
                    emit_event(CapturedEvent::RemoteInput(InputEvent::MouseMoveRel {
                        dx,
                        dy,
                    }));
                }
                return 1;
            }
            WM_LBUTTONDOWN => {
                emit_event(CapturedEvent::RemoteInput(InputEvent::MouseButton {
                    button: MouseButton::Left,
                    pressed: true,
                }));
                return 1;
            }
            WM_LBUTTONUP => {
                emit_event(CapturedEvent::RemoteInput(InputEvent::MouseButton {
                    button: MouseButton::Left,
                    pressed: false,
                }));
                return 1;
            }
            WM_RBUTTONDOWN => {
                emit_event(CapturedEvent::RemoteInput(InputEvent::MouseButton {
                    button: MouseButton::Right,
                    pressed: true,
                }));
                return 1;
            }
            WM_RBUTTONUP => {
                emit_event(CapturedEvent::RemoteInput(InputEvent::MouseButton {
                    button: MouseButton::Right,
                    pressed: false,
                }));
                return 1;
            }
            WM_MBUTTONDOWN => {
                emit_event(CapturedEvent::RemoteInput(InputEvent::MouseButton {
                    button: MouseButton::Middle,
                    pressed: true,
                }));
                return 1;
            }
            WM_MBUTTONUP => {
                emit_event(CapturedEvent::RemoteInput(InputEvent::MouseButton {
                    button: MouseButton::Middle,
                    pressed: false,
                }));
                return 1;
            }
            WM_XBUTTONDOWN | WM_XBUTTONUP => {
                let hi = ((info.mouseData >> 16) & 0xFFFF) as u16;
                let button = if hi == XBUTTON1 {
                    Some(MouseButton::Back)
                } else if hi == XBUTTON2 {
                    Some(MouseButton::Forward)
                } else {
                    None
                };
                if let Some(btn) = button {
                    emit_event(CapturedEvent::RemoteInput(InputEvent::MouseButton {
                        button: btn,
                        pressed: msg == WM_XBUTTONDOWN,
                    }));
                    return 1;
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((info.mouseData >> 16) & 0xFFFF) as i16 as i32;
                emit_event(CapturedEvent::RemoteInput(InputEvent::MouseWheel {
                    dx: 0,
                    dy: delta,
                }));
                return 1;
            }
            WM_MOUSEHWHEEL => {
                let delta = ((info.mouseData >> 16) & 0xFFFF) as i16 as i32;
                emit_event(CapturedEvent::RemoteInput(InputEvent::MouseWheel {
                    dx: delta,
                    dy: 0,
                }));
                return 1;
            }
            _ => {}
        }
    }
    CallNextHookEx(null_mut(), n_code, w_param, l_param)
}

unsafe extern "system" fn low_level_keyboard_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code >= 0 {
        let info = &*(l_param as *const KBDLLHOOKSTRUCT);
        if (info.flags & LLKHF_INJECTED) != 0 {
            return CallNextHookEx(null_mut(), n_code, w_param, l_param);
        }

        let msg = w_param as u32;
        let pressed = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
        let released = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
        if !pressed && !released {
            return CallNextHookEx(null_mut(), n_code, w_param, l_param);
        }

        let extended = (info.flags & LLKHF_EXTENDED) != 0;
        let code = KeyCode::from_windows_scancode(info.scanCode as u16, extended);
        let state = shared_hook_state();

        // Track modifier state for instant fail-safe unlock hotkey (`Ctrl + Alt + Esc`).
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
            if state.captured.swap(false, Ordering::AcqRel) {
                emit_event(CapturedEvent::EmergencyRelease);
                return 1;
            }
        }

        if state.captured.load(Ordering::Acquire) {
            emit_event(CapturedEvent::RemoteInput(InputEvent::Key { code, pressed }));
            return 1;
        }
    }
    CallNextHookEx(null_mut(), n_code, w_param, l_param)
}

struct WindowsCaptureHandle {
    thread_id: Arc<AtomicU32>,
    stopped: AtomicBool,
}

impl InputCaptureHandle for WindowsCaptureHandle {
    fn enter_remote_mode(&self, anchor_x: i32, anchor_y: i32) {
        let state = shared_hook_state();
        state.anchor_x.store(anchor_x, Ordering::Relaxed);
        state.anchor_y.store(anchor_y, Ordering::Relaxed);
        state.capture_entered_ms.store(now_ms(), Ordering::Relaxed);
        unsafe {
            SetCursorPos(anchor_x, anchor_y);
        }
        state.captured.store(true, Ordering::Release);
    }

    fn exit_remote_mode(&self, return_x: i32, return_y: i32) {
        let state = shared_hook_state();
        state.captured.store(false, Ordering::Release);
        unsafe {
            SetCursorPos(return_x, return_y);
        }
    }

    fn is_remote_captured(&self) -> bool {
        shared_hook_state().captured.load(Ordering::Acquire)
    }

    fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let state = shared_hook_state();
        state.captured.store(false, Ordering::Release);
        *state.tx.lock() = None;
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                PostThreadMessageW(tid, WM_QUIT, 0, 0);
            }
        }
    }
}

impl Drop for WindowsCaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn start_capture() -> Result<(Box<dyn InputCaptureHandle>, Receiver<CapturedEvent>), InputError> {
    let (tx, rx) = mpsc::sync_channel::<CapturedEvent>(4096);
    {
        let state = shared_hook_state();
        state.captured.store(false, Ordering::Release);
        state.ctrl_down.store(false, Ordering::Relaxed);
        state.alt_down.store(false, Ordering::Relaxed);
        *state.tx.lock() = Some(tx);
    }

    let thread_id = Arc::new(AtomicU32::new(0));
    let thread_id_clone = thread_id.clone();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();

    thread::Builder::new()
        .name("crosslink-win32-hooks".to_string())
        .spawn(move || unsafe {
            let tid = GetCurrentThreadId();
            thread_id_clone.store(tid, Ordering::Release);

            let hmod = GetModuleHandleW(null());
            let mouse_hook: HHOOK =
                SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), hmod, 0);
            if mouse_hook.is_null() {
                let _ = ready_tx.send(Err("SetWindowsHookExW(WH_MOUSE_LL) failed".to_string()));
                return;
            }
            let kb_hook: HHOOK =
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), hmod, 0);
            if kb_hook.is_null() {
                UnhookWindowsHookEx(mouse_hook);
                let _ = ready_tx.send(Err("SetWindowsHookExW(WH_KEYBOARD_LL) failed".to_string()));
                return;
            }

            debug!("Win32 low-level mouse & keyboard hooks installed (tid={tid})");
            let _ = ready_tx.send(Ok(()));

            let mut msg = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            UnhookWindowsHookEx(mouse_hook);
            UnhookWindowsHookEx(kb_hook);
            debug!("Win32 low-level hooks uninstalled");
        })
        .map_err(|e| InputError::CaptureInit(e.to_string()))?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok((
            Box::new(WindowsCaptureHandle {
                thread_id,
                stopped: AtomicBool::new(false),
            }),
            rx,
        )),
        Ok(Err(err)) => Err(InputError::CaptureInit(err)),
        Err(err) => Err(InputError::CaptureInit(err.to_string())),
    }
}

struct WindowsInjector {
    pressed_keys: Mutex<HashSet<KeyCode>>,
    pressed_buttons: Mutex<HashSet<MouseButton>>,
}

impl WindowsInjector {
    fn send_mouse_input(&self, mi: MOUSEINPUT) -> Result<(), InputError> {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi },
        };
        let sent = unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
        if sent == 0 {
            warn!("SendInput(MOUSE) returned 0 (possibly blocked by UIPI)");
        }
        Ok(())
    }

    fn send_key_raw(&self, code: KeyCode, pressed: bool) -> Result<(), InputError> {
        let Some((scancode, extended)) = code.to_windows_scancode() else {
            return Ok(());
        };
        let mut flags = KEYEVENTF_SCANCODE;
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !pressed {
            flags |= KEYEVENTF_KEYUP;
        }
        let ki = KEYBDINPUT {
            wVk: 0,
            wScan: scancode,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: 0,
        };
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        };
        let sent = unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
        if sent == 0 {
            warn!("SendInput(KEYBOARD) returned 0 (possibly blocked by UIPI)");
        }
        Ok(())
    }

    fn send_button_raw(&self, button: MouseButton, pressed: bool) -> Result<(), InputError> {
        let (flags, data) = match (button, pressed) {
            (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (MouseButton::Back, true) => (MOUSEEVENTF_XDOWN, XBUTTON1 as u32),
            (MouseButton::Back, false) => (MOUSEEVENTF_XUP, XBUTTON1 as u32),
            (MouseButton::Forward, true) => (MOUSEEVENTF_XDOWN, XBUTTON2 as u32),
            (MouseButton::Forward, false) => (MOUSEEVENTF_XUP, XBUTTON2 as u32),
        };
        self.send_mouse_input(MOUSEINPUT {
            dx: 0,
            dy: 0,
            mouseData: data,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: 0,
        })
    }
}

impl InputInjector for WindowsInjector {
    fn inject(&self, event: InputEvent, swap_ctrl_meta: bool) -> Result<(), InputError> {
        match event {
            InputEvent::MouseMoveRel { dx, dy } => {
                // Using SetCursorPos with current point keeps 1:1 DPI-consistent virtual desktop movement,
                // while also emitting MOUSEEVENTF_MOVE for games/apps watching mouse motion.
                unsafe {
                    let mut pt = POINT { x: 0, y: 0 };
                    if GetCursorPos(&mut pt) != 0 {
                        let screen = get_screen_info();
                        let min_x = screen.virtual_x;
                        let min_y = screen.virtual_y;
                        let max_x = screen.virtual_x + (screen.virtual_width - 1).max(1);
                        let max_y = screen.virtual_y + (screen.virtual_height - 1).max(1);
                        let nx = (pt.x + dx).clamp(min_x, max_x);
                        let ny = (pt.y + dy).clamp(min_y, max_y);
                        let abs_x = (((nx - min_x) as f64) * 65535.0
                            / (screen.virtual_width - 1).max(1) as f64)
                            .round() as i32;
                        let abs_y = (((ny - min_y) as f64) * 65535.0
                            / (screen.virtual_height - 1).max(1) as f64)
                            .round() as i32;
                        return self.send_mouse_input(MOUSEINPUT {
                            dx: abs_x,
                            dy: abs_y,
                            mouseData: 0,
                            dwFlags: MOUSEEVENTF_MOVE
                                | MOUSEEVENTF_ABSOLUTE
                                | MOUSEEVENTF_VIRTUALDESK,
                            time: 0,
                            dwExtraInfo: 0,
                        });
                    }
                }
                self.send_mouse_input(MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                })
            }
            InputEvent::MouseMoveAbs { norm_x, norm_y } => {
                let abs_x = (norm_x.clamp(0.0, 1.0) * 65535.0).round() as i32;
                let abs_y = (norm_y.clamp(0.0, 1.0) * 65535.0).round() as i32;
                self.send_mouse_input(MOUSEINPUT {
                    dx: abs_x,
                    dy: abs_y,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                })
            }
            InputEvent::MouseButton { button, pressed } => {
                {
                    let mut guard = self.pressed_buttons.lock();
                    if pressed {
                        guard.insert(button);
                    } else {
                        guard.remove(&button);
                    }
                }
                self.send_button_raw(button, pressed)
            }
            InputEvent::MouseWheel { dx, dy } => {
                if dy != 0 {
                    self.send_mouse_input(MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: (dy as i32) as u32,
                        dwFlags: MOUSEEVENTF_WHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    })?;
                }
                if dx != 0 {
                    self.send_mouse_input(MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: (dx as i32) as u32,
                        dwFlags: MOUSEEVENTF_HWHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    })?;
                }
                Ok(())
            }
            InputEvent::Key { code, pressed } => {
                let mapped = maybe_swap_key(code, swap_ctrl_meta);
                {
                    let mut guard = self.pressed_keys.lock();
                    if pressed {
                        guard.insert(mapped);
                    } else {
                        guard.remove(&mapped);
                    }
                }
                self.send_key_raw(mapped, pressed)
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
            SetCursorPos(x, y);
        }
        Ok(())
    }

    fn release_all(&self) -> Result<(), InputError> {
        let keys: Vec<KeyCode> = self.pressed_keys.lock().drain().collect();
        for k in keys {
            let _ = self.send_key_raw(k, false);
        }
        let buttons: Vec<MouseButton> = self.pressed_buttons.lock().drain().collect();
        for b in buttons {
            let _ = self.send_button_raw(b, false);
        }
        Ok(())
    }

    fn screen_info(&self) -> ScreenInfo {
        get_screen_info()
    }
}

pub fn create_injector() -> Result<Box<dyn InputInjector>, InputError> {
    Ok(Box::new(WindowsInjector {
        pressed_keys: Mutex::new(HashSet::new()),
        pressed_buttons: Mutex::new(HashSet::new()),
    }))
}
