use crate::{
    decode_file_uri_to_path, desktop_drop_target, edge_entry_coords, maybe_swap_key,
    shorten_display_path, CapturedEvent, ClientDragEvent, GlobalHotkey, HotkeySpec,
    InputCaptureHandle, InputError, InputInjector, ModifierState, PlatformDiagnostics,
};
use crosslink_protocol::{
    DropTargetInfo, DropTargetKind, Edge, HandoffKind, InputEvent, KeyCode, MonitorRect,
    MouseButton, OsKind, ScreenInfo,
};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::ffi::{c_void, OsString};
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, warn};
use windows_sys::core::{GUID, HRESULT};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, ERROR_ACCESS_DENIED, E_NOINTERFACE, HANDLE, HWND, LPARAM,
    LRESULT, POINT, RECT, S_OK, TRUE, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Ole::{
    OleInitialize, OleUninitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
    DROPEFFECT_NONE,
};
use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, OpenInputDesktop};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId, OpenProcess,
    OpenProcessToken, ProcessPowerThrottling, SetProcessInformation, SetThreadPriority,
    WaitForSingleObject, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    THREAD_PRIORITY_HIGHEST,
};
use windows_sys::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEMOUSE,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, SendInput, UnregisterHotKey, INPUT, INPUT_0, INPUT_KEYBOARD,
    INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOD_ALT,
    MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VK_CONTROL, VK_ESCAPE,
    VK_LBUTTON,
};
use windows_sys::Win32::UI::Shell::{
    DragQueryFileW, SHQueryUserNotificationState, ShellExecuteW, HDROP,
    QUERY_USER_NOTIFICATION_STATE, QUNS_ACCEPTS_NOTIFICATIONS, QUNS_QUIET_TIME,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, ClipCursor, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    FindWindowExW, GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetSystemMetrics, GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, KillTimer, PostMessageW, PostThreadMessageW, RegisterClassW, SetCursorPos,
    SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowPos, SetWindowsHookExW,
    ShowWindow, TranslateMessage, UnhookWindowsHookEx, WindowFromPoint, GA_ROOT, GWL_EXSTYLE,
    GWL_STYLE, HHOOK, HWND_TOPMOST, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED,
    LLMHF_INJECTED, LWA_ALPHA, MSLLHOOKSTRUCT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_REMOTESESSION, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SW_HIDE, SW_SHOWNORMAL,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_DISPLAYCHANGE, WM_HOTKEY, WM_INPUT, WM_KEYDOWN,
    WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_TIMER, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW, WS_CAPTION, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MAXIMIZE, WS_POPUP, WS_THICKFRAME,
    XBUTTON1, XBUTTON2,
};

#[link(name = "user32")]
extern "system" {
    fn LockWorkStation() -> BOOL;
}

#[link(name = "oleaut32")]
extern "system" {
    fn SysFreeString(bstr: *const u16);
    fn SysStringLen(bstr: *const u16) -> u32;
    fn VariantClear(pvarg: *mut VariantRaw) -> HRESULT;
}

#[repr(C)]
struct VariantRaw {
    vt: u16,
    reserved1: u16,
    reserved2: u16,
    reserved3: u16,
    data: [usize; 2],
}

const VT_DISPATCH: u16 = 9;
const VT_UNKNOWN: u16 = 13;

const CLSID_SHELL_WINDOWS: GUID = GUID {
    data1: 0x9BA0_5972,
    data2: 0xF6A8,
    data3: 0x11CF,
    data4: [0xA4, 0x42, 0x00, 0xA0, 0xC9, 0x0A, 0x8F, 0x39],
};

const IID_ISHELL_WINDOWS: GUID = GUID {
    data1: 0x85CB_6900,
    data2: 0x4D95,
    data3: 0x11CF,
    data4: [0x96, 0x0C, 0x00, 0x80, 0xC7, 0xF4, 0xEE, 0x85],
};

const IID_IENUM_VARIANT: GUID = GUID {
    data1: 0x0002_0404,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

const IID_IWEB_BROWSER_APP: GUID = GUID {
    data1: 0x0002_DF05,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

const IID_ISERVICE_PROVIDER: GUID = GUID {
    data1: 0x6D51_40C1,
    data2: 0x7436,
    data3: 0x11CE,
    data4: [0x80, 0x34, 0x00, 0xAA, 0x00, 0x60, 0x09, 0xFA],
};

const SID_STOP_LEVEL_BROWSER: GUID = GUID {
    data1: 0x4C96_BE40,
    data2: 0x915C,
    data3: 0x11CF,
    data4: [0x99, 0xD3, 0x00, 0xAA, 0x00, 0x4A, 0xE8, 0x37],
};

const IID_ISHELL_BROWSER: GUID = GUID {
    data1: 0x0002_14E2,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

const MONITORINFOF_PRIMARY_FLAG: u32 = 1;
const CF_HDROP_FMT: u16 = 15;
const MOUSE_MOVE_ABSOLUTE_FLAG: u16 = 0x0001;
const WM_APP_SHOW_CATCHER: u32 = WM_APP + 10;
const WM_APP_HIDE_CATCHER: u32 = WM_APP + 11;
const WM_APP_WARP_ANCHOR: u32 = WM_APP + 12;
const WM_APP_EXIT_WARP: u32 = WM_APP + 13;
const WM_APP_CLIP_CURSOR: u32 = WM_APP + 14;
const WM_APP_UNCLIP_CURSOR: u32 = WM_APP + 15;
const HOST_WATCHDOG_TIMER_ID: usize = 0x4857; // "HW"

static CURRENT_PROCESS_ELEVATED: OnceLock<bool> = OnceLock::new();

/// Opt out of Windows 11 EcoQoS (Efficiency Mode) CPU throttling and background timer throttling
/// so minimizing or hiding CrossLink's window never starves `WH_MOUSE_LL` or the 2ms input router.
pub fn disable_background_power_throttling() {
    unsafe {
        let hproc = GetCurrentProcess();
        let both = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        let ok = SetProcessInformation(
            hproc,
            ProcessPowerThrottling,
            (&both as *const PROCESS_POWER_THROTTLING_STATE) as *const c_void,
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        if ok == 0 {
            // Older Windows 10 builds reject `IGNORE_TIMER_RESOLUTION`; fall back to execution speed only.
            let speed_only = PROCESS_POWER_THROTTLING_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                StateMask: 0,
            };
            let _ = SetProcessInformation(
                hproc,
                ProcessPowerThrottling,
                (&speed_only as *const PROCESS_POWER_THROTTLING_STATE) as *const c_void,
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            );
        }
    }
}

fn is_current_process_elevated() -> bool {
    *CURRENT_PROCESS_ELEVATED.get_or_init(|| unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elev as *mut TOKEN_ELEVATION) as *mut c_void,
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        ok != 0 && elev.TokenIsElevated != 0
    })
}

/// Detect whether the currently active foreground window belongs to a higher-privilege
/// (Administrator) process while CrossLink itself is running non-elevated (UIPI blocks hooks).
fn is_foreground_window_elevated_blocked() -> bool {
    if is_current_process_elevated() {
        return false;
    }
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return false;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid == GetCurrentProcessId() {
            return false;
        }
        let hproc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if hproc.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut token: HANDLE = null_mut();
        let tok_ok = OpenProcessToken(hproc, TOKEN_QUERY, &mut token);
        if tok_ok == 0 || token.is_null() {
            let err = GetLastError();
            CloseHandle(hproc);
            return err == ERROR_ACCESS_DENIED;
        }
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len: u32 = 0;
        let info_ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elev as *mut TOKEN_ELEVATION) as *mut c_void,
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        CloseHandle(hproc);
        info_ok != 0 && elev.TokenIsElevated != 0
    }
}

const EDGE_BIT_LEFT: u8 = 1 << 0;
const EDGE_BIT_RIGHT: u8 = 1 << 1;
const EDGE_BIT_TOP: u8 = 1 << 2;
const EDGE_BIT_BOTTOM: u8 = 1 << 3;

const IID_IUNKNOWN: GUID = GUID {
    data1: 0x0000_0000,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

const IID_IDROPTARGET: GUID = GUID {
    data1: 0x0000_0122,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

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

struct EnumMonitorEx {
    device_name: [u16; 32],
    monitor: MonitorRect,
}

unsafe extern "system" fn monitor_ex_enum_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    use windows_sys::Win32::Graphics::Gdi::MONITORINFOEXW;
    let list = &mut *(lparam as *mut Vec<EnumMonitorEx>);
    let mut info: MONITORINFOEXW = std::mem::zeroed();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hmonitor, (&mut info as *mut MONITORINFOEXW) as *mut MONITORINFO) != 0 {
        let r = info.monitorInfo.rcMonitor;
        list.push(EnumMonitorEx {
            device_name: info.szDevice,
            monitor: MonitorRect {
                x: r.left,
                y: r.top,
                width: (r.right - r.left).max(1),
                height: (r.bottom - r.top).max(1),
                scale_factor: 1.0,
                is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY_FLAG) != 0,
            },
        });
    }
    TRUE
}

fn utf16_z_slice(buf: &[u16]) -> &[u16] {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    &buf[..len]
}

fn utf16_z_string(buf: &[u16]) -> String {
    String::from_utf16_lossy(utf16_z_slice(buf))
}

/// Resolve a stable non-empty display identity for an attached Windows display adapter.
///
/// Virtual Display Drivers (MTT VDD / IddCx / indirect display drivers) and multi-monitor
/// setups can expose their active monitor at a non-zero `iDevNum` or omit a PnP device
/// interface name under `EDD_GET_DEVICE_INTERFACE_NAME`. Probe active monitors first, then
/// fall back to `dwFlags = 0` and finally a deterministic adapter key so valid extended or
/// virtual displays are never discarded as `DesktopStatus::NoDisplay`.
unsafe fn resolve_display_output_id(
    adapter: &windows_sys::Win32::Graphics::Gdi::DISPLAY_DEVICEW,
) -> String {
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW};
    const DISPLAY_DEVICE_ACTIVE: u32 = 0x0000_0001;
    const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 0x0000_0001;

    let mut fallback_iface: Option<String> = None;
    for mon_idx in 0..16u32 {
        let mut panel: DISPLAY_DEVICEW = std::mem::zeroed();
        panel.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        if EnumDisplayDevicesW(
            adapter.DeviceName.as_ptr(),
            mon_idx,
            &mut panel,
            EDD_GET_DEVICE_INTERFACE_NAME,
        ) == 0
        {
            break;
        }
        let id = utf16_z_string(&panel.DeviceID);
        if !id.is_empty() {
            if (panel.StateFlags & DISPLAY_DEVICE_ACTIVE) != 0 {
                return id;
            }
            if fallback_iface.is_none() {
                fallback_iface = Some(id);
            }
        }
    }
    if let Some(id) = fallback_iface {
        return id;
    }

    let mut fallback_legacy: Option<String> = None;
    for mon_idx in 0..16u32 {
        let mut panel: DISPLAY_DEVICEW = std::mem::zeroed();
        panel.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        if EnumDisplayDevicesW(adapter.DeviceName.as_ptr(), mon_idx, &mut panel, 0) == 0 {
            break;
        }
        let dev_id = utf16_z_string(&panel.DeviceID);
        let id = if !dev_id.is_empty() {
            dev_id
        } else {
            utf16_z_string(&panel.DeviceKey)
        };
        if !id.is_empty() {
            if (panel.StateFlags & DISPLAY_DEVICE_ACTIVE) != 0 {
                return id;
            }
            if fallback_legacy.is_none() {
                fallback_legacy = Some(id);
            }
        }
    }
    if let Some(id) = fallback_legacy {
        return id;
    }

    let adapter_name = utf16_z_string(&adapter.DeviceName);
    let adapter_id = utf16_z_string(&adapter.DeviceID);
    if !adapter_id.is_empty() {
        format!("{adapter_name}|{adapter_id}")
    } else {
        adapter_name
    }
}

pub(super) fn desktop_outputs() -> Vec<super::DesktopOutput> {
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW};
    unsafe {
        let mut monitors: Vec<EnumMonitorEx> = Vec::new();
        let ok = EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(monitor_ex_enum_proc),
            (&mut monitors as *mut Vec<EnumMonitorEx>) as LPARAM,
        );
        if ok == 0 || monitors.is_empty() || monitors.len() > 4 {
            return Vec::new();
        }
        if !monitors.iter().any(|m| m.monitor.is_primary) {
            return Vec::new();
        }
        let mut adapters: Vec<DISPLAY_DEVICEW> = Vec::new();
        for index in 0..512 {
            let mut adapter: DISPLAY_DEVICEW = std::mem::zeroed();
            adapter.cb = size_of::<DISPLAY_DEVICEW>() as u32;
            if EnumDisplayDevicesW(null(), index, &mut adapter, 0) == 0 {
                break;
            }
            // DISPLAY_DEVICE_ATTACHED_TO_DESKTOP = 0x1
            if (adapter.StateFlags & 1) == 0 {
                continue;
            }
            adapters.push(adapter);
        }

        let mut outputs = Vec::with_capacity(monitors.len());
        for entry in monitors {
            let monitor = entry.monitor;
            if monitor.width < 2 || monitor.height < 2 {
                return Vec::new();
            }
            let Some(adapter) = adapters
                .iter()
                .find(|a| utf16_z_slice(&a.DeviceName) == utf16_z_slice(&entry.device_name))
            else {
                return Vec::new();
            };
            let id = resolve_display_output_id(adapter);
            if id.is_empty() {
                return Vec::new();
            }
            let hardware = utf16_z_string(&adapter.DeviceID).to_ascii_lowercase();
            let name_lower = utf16_z_string(&adapter.DeviceString).to_ascii_lowercase();
            let virtual_display = hardware.contains("mttvdd")
                || hardware.contains("vdd")
                || hardware.contains("iddcx")
                || hardware.contains("rdpidd")
                || name_lower.contains("virtual display")
                || name_lower.contains("remote display")
                || name_lower.contains("gameviewer")
                || name_lower.contains("orayidd")
                || name_lower.contains("parsec")
                || name_lower.contains("idd sample");
            outputs.push(super::DesktopOutput {
                id,
                virtual_display,
                monitor,
            });
        }
        outputs.sort_by_key(|o| (o.monitor.x, o.monitor.y, !o.monitor.is_primary));
        outputs
    }
}

pub(super) fn desktop_output() -> Option<super::DesktopOutput> {
    let outputs = desktop_outputs();
    if outputs.len() == 1 {
        outputs.into_iter().next()
    } else {
        outputs.into_iter().find(|o| o.monitor.is_primary)
    }
}

pub fn get_screen_info() -> ScreenInfo {
    unsafe {
        let mut monitors: Vec<MonitorRect> = Vec::new();
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(monitor_enum_proc),
            (&mut monitors as *mut Vec<MonitorRect>) as LPARAM,
        );

        if !monitors.is_empty() {
            monitors.sort_by_key(|m| (m.x, m.y, !m.is_primary));
            // Compute the virtual desktop bounding box directly from `EnumDisplayMonitors`
            // so `ScreenInfo.virtual_*` stays 100% consistent with `monitors` even under
            // mixed-DPI multi-monitor arrangements or mid-hotplug transitions where
            // `GetSystemMetrics(SM_*VIRTUALSCREEN)` can transiently disagree.
            let mut min_x = i32::MAX;
            let mut min_y = i32::MAX;
            let mut max_x = i32::MIN;
            let mut max_y = i32::MIN;
            for m in &monitors {
                min_x = min_x.min(m.x);
                min_y = min_y.min(m.y);
                max_x = max_x.max(m.x.saturating_add(m.width));
                max_y = max_y.max(m.y.saturating_add(m.height));
            }
            let vw = max_x.saturating_sub(min_x);
            let vh = max_y.saturating_sub(min_y);
            if vw > 0 && vh > 0 {
                return ScreenInfo {
                    virtual_x: min_x,
                    virtual_y: min_y,
                    virtual_width: vw,
                    virtual_height: vh,
                    monitors,
                };
            }
        }

        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);

        if vw <= 0 || vh <= 0 {
            return ScreenInfo::default();
        }
        ScreenInfo {
            virtual_x: vx,
            virtual_y: vy,
            virtual_width: vw,
            virtual_height: vh,
            monitors: vec![MonitorRect {
                x: vx,
                y: vy,
                width: vw,
                height: vh,
                scale_factor: 1.0,
                is_primary: true,
            }],
        }
    }
}

pub fn is_remote_desktop_session() -> bool {
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

pub fn is_input_desktop_accessible() -> bool {
    const DESKTOP_READOBJECTS: u32 = 0x0001;
    unsafe {
        let desk = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desk.is_null() {
            false
        } else {
            CloseDesktop(desk);
            true
        }
    }
}

pub fn is_process_elevated() -> bool {
    is_current_process_elevated()
}

pub fn is_foreground_elevated_blocked() -> bool {
    is_foreground_window_elevated_blocked()
}

pub fn wait_for_process_exit(pid: u32, timeout_ms: u32) {
    unsafe {
        if pid == 0 || pid == GetCurrentProcessId() {
            return;
        }
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return;
        }
        let _ = WaitForSingleObject(handle, timeout_ms);
        CloseHandle(handle);
    }
    // Brief grace window so Win32 releases sockets and WebView2 profile locks completely.
    thread::sleep(Duration::from_millis(60));
}

pub fn relaunch_as_admin() -> Result<(), InputError> {
    if is_current_process_elevated() {
        return Ok(());
    }
    let exe_path = std::env::current_exe()
        .map_err(|e| InputError::PermissionDenied(format!("无法定位当前程序路径: {e}")))?;
    let verb: Vec<u16> = "runas\0".encode_utf16().collect();
    let mut exe_w: Vec<u16> = exe_path.as_os_str().encode_wide().collect();
    exe_w.push(0);
    let params: Vec<u16> = format!("--wait-pid {}\0", unsafe { GetCurrentProcessId() })
        .encode_utf16()
        .collect();
    let dir_w: Option<Vec<u16>> = exe_path.parent().map(|p| {
        let mut w: Vec<u16> = p.as_os_str().encode_wide().collect();
        w.push(0);
        w
    });

    let res = unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            exe_w.as_ptr(),
            params.as_ptr(),
            dir_w.as_ref().map_or(null(), |d| d.as_ptr()),
            SW_SHOWNORMAL,
        )
    } as isize;

    if res > 32 {
        Ok(())
    } else {
        let last_err = unsafe { GetLastError() };
        const SE_ERR_ACCESSDENIED: isize = 5;
        const ERROR_CANCELLED: u32 = 1223;
        if res == SE_ERR_ACCESSDENIED || last_err == ERROR_CANCELLED {
            Err(InputError::PermissionDenied("已取消管理员授权".into()))
        } else {
            Err(InputError::PermissionDenied(format!(
                "请求管理员权限失败 (code={res}, err={last_err})"
            )))
        }
    }
}

pub fn check_diagnostics() -> PlatformDiagnostics {
    let elevated = is_current_process_elevated();
    let mut warnings = Vec::new();
    if !elevated {
        warnings.push(
            "提示：当前未以管理员身份运行。当管理员权限窗口（如任务管理器、管理员终端/IDE）位于前台时，Windows UIPI 会拦截跨屏捕获或键鼠注入；点击「以管理员身份重启」即可全程无缝操控。"
                .to_string(),
        );
    }
    if is_remote_desktop_session() {
        warnings.push(
            "提示：当前处于 Windows 远程桌面 (RDP) 会话。最小化或关闭 RDP 窗口后 Windows 会立即暂停画面采集导致无屏模式中断，且 RDP 会话无法驱动本地多块虚拟扩展屏；建议在本地控制台会话启用 Virtual Display Driver（支持 1–4 块扩展屏），或改用 UU远程/ToDesk 管理无屏主机。"
                .to_string(),
        );
    }
    PlatformDiagnostics {
        os: OsKind::Windows,
        display_server: "Win32 Desktop".to_string(),
        capture_ready: true,
        inject_ready: true,
        is_elevated: elevated,
        warnings,
    }
}

/// Resolve the exact directory currently open in a Windows File Explorer (`CabinetWClass`)
/// window — including Windows 11 multi-tab Explorer — using pure-Rust COM `IShellWindows`
/// (< 1ms, zero subprocesses, works in every Windows display language).
fn resolve_explorer_window_dir(target_root_hwnd: HWND) -> Option<PathBuf> {
    unsafe {
        let init_hr = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let should_uninit = init_hr >= 0; // S_OK or S_FALSE

        let result = query_shell_windows_for_hwnd(target_root_hwnd);

        if should_uninit {
            CoUninitialize();
        }
        result
    }
}

unsafe fn com_release(ptr: *mut c_void) {
    if !ptr.is_null() {
        let vtbl = *(ptr as *const *const *const c_void);
        if !vtbl.is_null() {
            let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(*vtbl.add(2));
            release(ptr);
        }
    }
}

unsafe fn com_query_interface(ptr: *mut c_void, riid: *const GUID) -> Option<*mut c_void> {
    if ptr.is_null() {
        return None;
    }
    let vtbl = *(ptr as *const *const *const c_void);
    if vtbl.is_null() {
        return None;
    }
    let qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT =
        std::mem::transmute(*vtbl.add(0));
    let mut out: *mut c_void = null_mut();
    if qi(ptr, riid, &mut out) >= 0 && !out.is_null() {
        Some(out)
    } else {
        None
    }
}

unsafe fn bstr_to_string_and_free(bstr: *const u16) -> Option<String> {
    if bstr.is_null() {
        return None;
    }
    let len = SysStringLen(bstr) as usize;
    let s = if len > 0 {
        let slice = std::slice::from_raw_parts(bstr, len);
        String::from_utf16_lossy(slice)
    } else {
        String::new()
    };
    SysFreeString(bstr);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

unsafe fn query_shell_windows_for_hwnd(target_root_hwnd: HWND) -> Option<PathBuf> {
    let tab_cls: Vec<u16> = "ShellTabWindowClass\0".encode_utf16().collect();
    let active_tab_hwnd = FindWindowExW(target_root_hwnd, null_mut(), tab_cls.as_ptr(), null());

    let mut shell_windows: *mut c_void = null_mut();
    let hr = CoCreateInstance(
        &CLSID_SHELL_WINDOWS,
        null_mut(),
        CLSCTX_ALL,
        &IID_ISHELL_WINDOWS,
        &mut shell_windows,
    );
    if hr < 0 || shell_windows.is_null() {
        return None;
    }

    // IShellWindows::_NewEnum is vtable slot 9 (IUnknown 0..2, IDispatch 3..6, Count 7, Item 8, _NewEnum 9).
    let sw_vtbl = *(shell_windows as *const *const *const c_void);
    let new_enum: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
        std::mem::transmute(*sw_vtbl.add(9));
    let mut enum_unk: *mut c_void = null_mut();
    let hr_enum = new_enum(shell_windows, &mut enum_unk);
    com_release(shell_windows);
    if hr_enum < 0 || enum_unk.is_null() {
        return None;
    }

    let enum_var = com_query_interface(enum_unk, &IID_IENUM_VARIANT);
    com_release(enum_unk);
    let Some(enum_var) = enum_var else {
        return None;
    };

    // IEnumVARIANT::Next is vtable slot 3.
    let ev_vtbl = *(enum_var as *const *const *const c_void);
    let next_fn: unsafe extern "system" fn(
        *mut c_void,
        u32,
        *mut VariantRaw,
        *mut u32,
    ) -> HRESULT = std::mem::transmute(*ev_vtbl.add(3));

    let mut fallback_match: Option<PathBuf> = None;
    let mut exact_tab_match: Option<PathBuf> = None;

    for _ in 0..256 {
        let mut var: VariantRaw = std::mem::zeroed();
        let mut fetched: u32 = 0;
        let hr_next = next_fn(enum_var, 1, &mut var, &mut fetched);
        if hr_next != S_OK || fetched == 0 {
            let _ = VariantClear(&mut var);
            break;
        }

        if (var.vt == VT_DISPATCH || var.vt == VT_UNKNOWN) && var.data[0] != 0 {
            let disp = var.data[0] as *mut c_void;
            if let Some(browser) = com_query_interface(disp, &IID_IWEB_BROWSER_APP) {
                let wb_vtbl = *(browser as *const *const *const c_void);
                // IWebBrowserApp::get_HWND is vtable slot 37.
                let get_hwnd: unsafe extern "system" fn(*mut c_void, *mut isize) -> HRESULT =
                    std::mem::transmute(*wb_vtbl.add(37));
                let mut win_hwnd: isize = 0;
                if get_hwnd(browser, &mut win_hwnd) >= 0 && win_hwnd == target_root_hwnd as isize {
                    // IWebBrowser::get_LocationURL is vtable slot 30.
                    let get_url: unsafe extern "system" fn(
                        *mut c_void,
                        *mut *const u16,
                    ) -> HRESULT = std::mem::transmute(*wb_vtbl.add(30));
                    let mut url_bstr: *const u16 = null();
                    if get_url(browser, &mut url_bstr) >= 0 {
                        if let Some(url) = bstr_to_string_and_free(url_bstr) {
                            if let Some(path) = decode_file_uri_to_path(&url) {
                                if path.is_dir() {
                                    // On Windows 11 multi-tab Explorer, match the exact active tab via IShellBrowser::GetWindow.
                                    let mut is_active_tab = false;
                                    if !active_tab_hwnd.is_null() {
                                        if let Some(sp) =
                                            com_query_interface(browser, &IID_ISERVICE_PROVIDER)
                                        {
                                            let sp_vtbl = *(sp as *const *const *const c_void);
                                            let query_service: unsafe extern "system" fn(
                                                *mut c_void,
                                                *const GUID,
                                                *const GUID,
                                                *mut *mut c_void,
                                            )
                                                -> HRESULT = std::mem::transmute(*sp_vtbl.add(3));
                                            let mut sb: *mut c_void = null_mut();
                                            if query_service(
                                                sp,
                                                &SID_STOP_LEVEL_BROWSER,
                                                &IID_ISHELL_BROWSER,
                                                &mut sb,
                                            ) >= 0
                                                && !sb.is_null()
                                            {
                                                let sb_vtbl = *(sb as *const *const *const c_void);
                                                let sb_get_hwnd: unsafe extern "system" fn(
                                                    *mut c_void,
                                                    *mut HWND,
                                                )
                                                    -> HRESULT =
                                                    std::mem::transmute(*sb_vtbl.add(3));
                                                let mut tab_hwnd: HWND = null_mut();
                                                if sb_get_hwnd(sb, &mut tab_hwnd) >= 0
                                                    && tab_hwnd == active_tab_hwnd
                                                {
                                                    is_active_tab = true;
                                                }
                                                com_release(sb);
                                            }
                                            com_release(sp);
                                        }
                                    }

                                    if is_active_tab {
                                        exact_tab_match = Some(path);
                                    } else if fallback_match.is_none() {
                                        fallback_match = Some(path);
                                    }
                                }
                            }
                        }
                    }
                }
                com_release(browser);
            }
        }

        let _ = VariantClear(&mut var);
        if exact_tab_match.is_some() {
            break;
        }
    }

    com_release(enum_var);
    exact_tab_match.or(fallback_match)
}

/// Probe the exact Windows drop destination underneath the current mouse cursor:
/// Desktop wallpaper, open File Explorer directory (including Windows 11 tabs), or target app window.
pub fn probe_drop_target_at_cursor() -> DropTargetInfo {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut pt) == 0 {
            return DropTargetInfo::default();
        }
        let hwnd = WindowFromPoint(pt);
        if hwnd.is_null() {
            return desktop_drop_target("Windows 桌面");
        }
        let mut cls_buf = [0u16; 128];
        let n = GetClassNameW(hwnd, cls_buf.as_mut_ptr(), cls_buf.len() as i32);
        let cls = String::from_utf16_lossy(&cls_buf[..n.max(0) as usize]);

        let root = GetAncestor(hwnd, GA_ROOT);
        let target_hwnd = if !root.is_null() { root } else { hwnd };
        let rn = GetClassNameW(target_hwnd, cls_buf.as_mut_ptr(), cls_buf.len() as i32);
        let root_cls = String::from_utf16_lossy(&cls_buf[..rn.max(0) as usize]);

        if matches!(root_cls.as_str(), "Progman" | "WorkerW")
            || matches!(
                cls.as_str(),
                "Progman" | "WorkerW" | "SHELLDLL_DefView" | "SysListView32"
            )
        {
            return desktop_drop_target("Windows 桌面");
        }

        if root_cls == "CabinetWClass" || root_cls == "ExploreWClass" {
        if let Some(dir) = resolve_explorer_window_dir(target_hwnd) {
            return DropTargetInfo {
                kind: DropTargetKind::Directory,
                display_label: shorten_display_path(&dir),
                directory_path: Some(dir.to_string_lossy().to_string()),
                app_name: "文件资源管理器".to_string(),
            };
        }
        }

        let mut title_buf = [0u16; 256];
        let tn = GetWindowTextW(target_hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        let title = String::from_utf16_lossy(&title_buf[..tn.max(0) as usize])
            .trim()
            .to_string();
        let display = if title.is_empty() {
            "当前窗口".to_string()
        } else if title.chars().count() > 28 {
            let short: String = title.chars().take(26).collect();
            format!("{short}…")
        } else {
            title.clone()
        };

        DropTargetInfo {
            kind: DropTargetKind::AppWindow,
            directory_path: None,
            display_label: display,
            app_name: title,
        }
    }
}

/// Detect whether the cursor is currently directly over the Windows Desktop wallpaper/icons.
pub fn is_cursor_over_desktop() -> bool {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut pt) == 0 {
            return false;
        }
        let hwnd = WindowFromPoint(pt);
        if hwnd.is_null() {
            return true;
        }
        let mut cls_buf = [0u16; 128];
        let n = GetClassNameW(hwnd, cls_buf.as_mut_ptr(), cls_buf.len() as i32);
        let cls = String::from_utf16_lossy(&cls_buf[..n.max(0) as usize]);

        let root = GetAncestor(hwnd, GA_ROOT);
        let root_cls = if !root.is_null() {
            let rn = GetClassNameW(root, cls_buf.as_mut_ptr(), cls_buf.len() as i32);
            String::from_utf16_lossy(&cls_buf[..rn.max(0) as usize])
        } else {
            String::new()
        };

        matches!(root_cls.as_str(), "Progman" | "WorkerW")
            || matches!(
                cls.as_str(),
                "Progman" | "WorkerW" | "SHELLDLL_DefView" | "SysListView32"
            )
    }
}

/// Focus the top-level window currently under the cursor so a cross-screen Ctrl+V lands inside it.
pub fn focus_window_under_cursor() {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut pt) == 0 {
            return;
        }
        let hwnd = WindowFromPoint(pt);
        if hwnd.is_null() {
            return;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        let target = if !root.is_null() { root } else { hwnd };
        SetForegroundWindow(target);
    }
}

pub fn get_cursor_position() -> (i32, i32) {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut pt) != 0 {
            (pt.x, pt.y)
        } else {
            (0, 0)
        }
    }
}

pub fn is_left_button_down() -> bool {
    unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 }
}

/// Pure fullscreen-window classifier shared by `is_foreground_fullscreen` and unit tests.
/// Distinguishes genuine exclusive/borderless fullscreen games, F11 video, and presentations from
/// maximized custom-chrome desktop apps (Electron/Chrome/VSCode/WeChat), auto-hide taskbar apps,
/// and desktop shell overlays exposed when CrossLink is minimized.
fn classify_fullscreen_candidate(
    quns: Option<QUERY_USER_NOTIFICATION_STATE>,
    is_iconic: bool,
    style: u32,
    ex_style: u32,
    class_name: &str,
    win_rect: (i32, i32, i32, i32),
    mon_rect: (i32, i32, i32, i32),
) -> bool {
    if is_iconic {
        return false;
    }
    if let Some(qstate) = quns {
        if qstate == QUNS_RUNNING_D3D_FULL_SCREEN {
            return true;
        }
        // Windows Shell explicitly confirms normal desktop (no fullscreen/D3D/presentation active).
        if qstate == QUNS_ACCEPTS_NOTIFICATIONS || qstate == QUNS_QUIET_TIME {
            return false;
        }
    }
    // Normal windows with title bars (even maximized with auto-hide taskbar) retain WS_CAPTION.
    if (style & WS_CAPTION) == WS_CAPTION {
        return false;
    }
    // Maximized resizable custom-chrome/frameless desktop apps (Electron, Chrome, WeChat, Qt, etc.)
    // keep WS_MAXIMIZE + WS_THICKFRAME; true fullscreen games and F11 video strip both.
    if (style & WS_MAXIMIZE) != 0 && (style & WS_THICKFRAME) != 0 {
        return false;
    }
    // Floating tool/widget/desktop organizer windows are never fullscreen games.
    if (ex_style & WS_EX_TOOLWINDOW) != 0 {
        return false;
    }
    if matches!(
        class_name,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Shell_Desktop"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "TaskListThumbnailWnd"
            | "Xaml_WindowedPopupClass"
            | "CrossLinkEdgeDropCatcher"
    ) {
        return false;
    }
    let (wl, wt, wr, wb) = win_rect;
    let (ml, mt, mr, mb) = mon_rect;
    wl <= ml + 2 && wt <= mt + 2 && wr >= mr - 2 && wb >= mb - 2
}

/// Detect whether the foreground Windows window is a true borderless/exclusive fullscreen app
/// (game, fullscreen video, PPT) while ignoring our own windows and normal maximized desktop apps.
pub fn is_foreground_fullscreen() -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return false;
        }
        // Never treat CrossLink's own windows (main console, overlay HUD, sidecar) as a fullscreen game.
        let mut owner_pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut owner_pid);
        if owner_pid == GetCurrentProcessId() {
            return false;
        }
        let is_iconic = IsIconic(hwnd) != 0;
        if is_iconic {
            return false;
        }
        let mut qstate: QUERY_USER_NOTIFICATION_STATE = 0;
        let quns = (SHQueryUserNotificationState(&mut qstate) == S_OK).then_some(qstate);
        if quns == Some(QUNS_RUNNING_D3D_FULL_SCREEN) {
            return true;
        }
        if matches!(quns, Some(QUNS_ACCEPTS_NOTIFICATIONS | QUNS_QUIET_TIME)) {
            return false;
        }

        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let mut cls_buf = [0u16; 128];
        let n = GetClassNameW(hwnd, cls_buf.as_mut_ptr(), cls_buf.len() as i32);
        let cls = String::from_utf16_lossy(&cls_buf[..n.max(0) as usize]);

        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return false;
        }
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if hmon.is_null() {
            return false;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut mi) == 0 {
            return false;
        }
        let m = mi.rcMonitor;
        classify_fullscreen_candidate(
            quns,
            is_iconic,
            style,
            ex_style,
            cls.as_str(),
            (rect.left, rect.top, rect.right, rect.bottom),
            (m.left, m.top, m.right, m.bottom),
        )
    }
}

pub fn open_accessibility_settings() {}

pub fn repair_accessibility_permissions(_force_resign: bool) -> Result<String, InputError> {
    Ok("当前系统无需修复 macOS 辅助功能权限。".to_string())
}

pub fn lock_workstation() -> Result<(), InputError> {
    let ok = unsafe { LockWorkStation() };
    if ok != 0 {
        Ok(())
    } else {
        Err(InputError::InjectFailed("LockWorkStation failed".into()))
    }
}

fn send_vk_chord(modifier_vk: u16, key_vk: u16) {
    unsafe {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: modifier_vk,
                        wScan: 0,
                        dwFlags: 0,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: key_vk,
                        wScan: 0,
                        dwFlags: 0,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: key_vk,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: modifier_vk,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        SendInput(4, inputs.as_ptr(), size_of::<INPUT>() as i32);
    }
}

fn read_clipboard_unicode_text() -> Option<String> {
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        if OpenClipboard(null_mut()) == 0 {
            return None;
        }
        let mut out = None;
        let handle = GetClipboardData(CF_UNICODETEXT);
        if !handle.is_null() {
            let ptr = GlobalLock(handle) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                while *ptr.add(len) != 0 && len < 8192 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                out = Some(String::from_utf16_lossy(slice));
                GlobalUnlock(handle);
            }
        }
        CloseClipboard();
        out
    }
}

/// Grab active browser tab URL on Windows via `Ctrl+L` -> `Ctrl+C` -> `Esc` when a browser is focused.
pub fn capture_active_browser_url() -> Option<(HandoffKind, String)> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut cls_buf = [0u16; 128];
        let cn = GetClassNameW(hwnd, cls_buf.as_mut_ptr(), cls_buf.len() as i32);
        let cls = String::from_utf16_lossy(&cls_buf[..cn.max(0) as usize]);

        let mut title_buf = [0u16; 256];
        let tn = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        let title = String::from_utf16_lossy(&title_buf[..tn.max(0) as usize]).to_lowercase();

        let is_browser = cls == "Chrome_WidgetWin_1"
            || cls == "MozillaWindowClass"
            || title.contains("chrome")
            || title.contains("edge")
            || title.contains("firefox")
            || title.contains("brave")
            || title.contains("arc")
            || title.contains("lucent")
            || title.contains("vivaldi")
            || title.contains("opera");
        if !is_browser {
            return None;
        }
    }

    // Focus address bar, copy URL, restore focus.
    send_vk_chord(VK_CONTROL, b'L' as u16);
    thread::sleep(Duration::from_millis(55));
    send_vk_chord(VK_CONTROL, b'C' as u16);
    thread::sleep(Duration::from_millis(75));
    send_synthetic_escape();

    let text = read_clipboard_unicode_text()?;
    let trimmed = text.trim().to_string();
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        Some((HandoffKind::Url, trimmed))
    } else {
        None
    }
}

pub fn open_url_in_default_browser(url: &str) -> Result<(), InputError> {
    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    let target: Vec<u16> = format!("{url}\0").encode_utf16().collect();
    let res = unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if (res as isize) > 32 {
        Ok(())
    } else {
        Err(InputError::InjectFailed("ShellExecuteW open URL failed".into()))
    }
}

/// Synthesize a clean Escape keypress to cancel Explorer's local `DoDragDrop` loop
/// while keeping the user's physical left mouse button held down.
fn send_synthetic_escape() {
    unsafe {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_ESCAPE,
                        wScan: 0x01,
                        dwFlags: 0,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_ESCAPE,
                        wScan: 0x01,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        SendInput(2, inputs.as_ptr(), size_of::<INPUT>() as i32);
    }
}

struct HookSharedState {
    captured: AtomicBool,
    native_cursor_mode: AtomicBool,
    clip_enabled: AtomicBool,
    clip_left: AtomicI32,
    clip_top: AtomicI32,
    clip_right: AtomicI32,
    clip_bottom: AtomicI32,
    native_cur_x: AtomicI32,
    native_cur_y: AtomicI32,
    edge_push_x: AtomicI32,
    edge_push_y: AtomicI32,
    anchor_x: AtomicI32,
    anchor_y: AtomicI32,
    return_x: AtomicI32,
    return_y: AtomicI32,
    capture_entered_ms: AtomicU64,
    raw_input_registered: AtomicBool,
    last_raw_input_ms: AtomicU64,
    mouse_hook_handle: AtomicIsize,
    kb_hook_handle: AtomicIsize,
    last_mouse_hook_ms: AtomicU64,
    wd_last_pos_x: AtomicI32,
    wd_last_pos_y: AtomicI32,
    wd_last_bounds_ms: AtomicU64,
    wd_last_reinstall_ms: AtomicU64,
    wd_last_uipi_notice_ms: AtomicU64,
    ctrl_down: AtomicBool,
    alt_down: AtomicBool,
    shift_down: AtomicBool,
    meta_down: AtomicBool,
    snip_hotkey_packed: AtomicU32,
    // Cross-screen file drag state
    local_left_down: AtomicBool,
    remote_file_dragging: AtomicBool,
    connected_edges_mask: AtomicU8,
    catcher_hwnd: AtomicIsize,
    catcher_visible: AtomicBool,
    catcher_edge: AtomicU8,
    catcher_cursor_x: AtomicI32,
    catcher_cursor_y: AtomicI32,
    catcher_last_x: AtomicI32,
    catcher_last_y: AtomicI32,
    drag_catch_suppressed: AtomicBool,
    last_drag_trigger_ms: AtomicU64,
    vx: AtomicI32,
    vy: AtomicI32,
    vw: AtomicI32,
    vh: AtomicI32,
    monitor_count: AtomicU32,
    tx: Mutex<Option<SyncSender<CapturedEvent>>>,
}

static HOOK_STATE: OnceLock<Arc<HookSharedState>> = OnceLock::new();

fn shared_hook_state() -> &'static Arc<HookSharedState> {
    HOOK_STATE.get_or_init(|| {
        let s = get_screen_info();
        Arc::new(HookSharedState {
            captured: AtomicBool::new(false),
            native_cursor_mode: AtomicBool::new(false),
            clip_enabled: AtomicBool::new(true),
            clip_left: AtomicI32::new(s.virtual_x),
            clip_top: AtomicI32::new(s.virtual_y),
            clip_right: AtomicI32::new(s.virtual_x + s.virtual_width.max(1)),
            clip_bottom: AtomicI32::new(s.virtual_y + s.virtual_height.max(1)),
            native_cur_x: AtomicI32::new(500),
            native_cur_y: AtomicI32::new(500),
            edge_push_x: AtomicI32::new(0),
            edge_push_y: AtomicI32::new(0),
            anchor_x: AtomicI32::new(500),
            anchor_y: AtomicI32::new(500),
            return_x: AtomicI32::new(500),
            return_y: AtomicI32::new(500),
            capture_entered_ms: AtomicU64::new(0),
            raw_input_registered: AtomicBool::new(false),
            last_raw_input_ms: AtomicU64::new(0),
            mouse_hook_handle: AtomicIsize::new(0),
            kb_hook_handle: AtomicIsize::new(0),
            last_mouse_hook_ms: AtomicU64::new(0),
            wd_last_pos_x: AtomicI32::new(i32::MIN),
            wd_last_pos_y: AtomicI32::new(i32::MIN),
            wd_last_bounds_ms: AtomicU64::new(0),
            wd_last_reinstall_ms: AtomicU64::new(0),
            wd_last_uipi_notice_ms: AtomicU64::new(0),
            ctrl_down: AtomicBool::new(false),
            alt_down: AtomicBool::new(false),
            shift_down: AtomicBool::new(false),
            meta_down: AtomicBool::new(false),
            snip_hotkey_packed: AtomicU32::new(HotkeySpec::pack(Some(HotkeySpec::default_snip()))),
            local_left_down: AtomicBool::new(false),
            remote_file_dragging: AtomicBool::new(false),
            connected_edges_mask: AtomicU8::new(0),
            catcher_hwnd: AtomicIsize::new(0),
            catcher_visible: AtomicBool::new(false),
            catcher_edge: AtomicU8::new(0),
            catcher_cursor_x: AtomicI32::new(0),
            catcher_cursor_y: AtomicI32::new(0),
            catcher_last_x: AtomicI32::new(0),
            catcher_last_y: AtomicI32::new(0),
            drag_catch_suppressed: AtomicBool::new(false),
            last_drag_trigger_ms: AtomicU64::new(0),
            vx: AtomicI32::new(s.virtual_x),
            vy: AtomicI32::new(s.virtual_y),
            vw: AtomicI32::new(s.virtual_width),
            vh: AtomicI32::new(s.virtual_height),
            monitor_count: AtomicU32::new(s.monitors.len() as u32),
            tx: Mutex::new(None),
        })
    })
}

fn refresh_hook_screen_bounds(state: &HookSharedState) -> bool {
    let s = get_screen_info();
    let vw = s.virtual_width.max(1);
    let vh = s.virtual_height.max(1);
    let mc = s.monitors.len() as u32;
    let prev_vx = state.vx.swap(s.virtual_x, Ordering::Relaxed);
    let prev_vy = state.vy.swap(s.virtual_y, Ordering::Relaxed);
    let prev_vw = state.vw.swap(vw, Ordering::Relaxed);
    let prev_vh = state.vh.swap(vh, Ordering::Relaxed);
    let prev_mc = state.monitor_count.swap(mc, Ordering::Relaxed);
    prev_vx != s.virtual_x || prev_vy != s.virtual_y || prev_vw != vw || prev_vh != vh || prev_mc != mc
}

fn emit_event(evt: CapturedEvent) {
    if let Some(guard) = shared_hook_state().tx.try_lock() {
        if let Some(tx) = guard.as_ref() {
            let _ = tx.try_send(evt);
        }
    }
}

fn post_hide_catcher(state: &HookSharedState) {
    if state.catcher_visible.swap(false, Ordering::AcqRel) {
        let raw = state.catcher_hwnd.load(Ordering::Acquire);
        if raw != 0 {
            unsafe {
                PostMessageW(raw as HWND, WM_APP_HIDE_CATCHER, 0, 0);
            }
        }
    }
}

/// Detect whether `(x, y)` is within `margin` pixels of any currently connected screen edge.
/// Returns `Some(edge_idx)` where `0=Left, 1=Right, 2=Top, 3=Bottom`.
fn detect_near_connected_edge(state: &HookSharedState, x: i32, y: i32, margin: i32) -> Option<u8> {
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
        return Some(0);
    }
    if (mask & EDGE_BIT_RIGHT) != 0 && x >= max_x - margin {
        return Some(1);
    }
    if (mask & EDGE_BIT_TOP) != 0 && y <= vy + margin {
        return Some(2);
    }
    if (mask & EDGE_BIT_BOTTOM) != 0 && y >= max_y - margin {
        return Some(3);
    }
    None
}

fn edge_and_norm_from_idx(state: &HookSharedState, edge_idx: u8, x: i32, y: i32) -> (Edge, f32) {
    let vx = state.vx.load(Ordering::Relaxed);
    let vy = state.vy.load(Ordering::Relaxed);
    let vw = state.vw.load(Ordering::Relaxed).max(1) as f32;
    let vh = state.vh.load(Ordering::Relaxed).max(1) as f32;
    match edge_idx {
        0 => (Edge::Left, ((y - vy) as f32 / vh).clamp(0.02, 0.98)),
        1 => (Edge::Right, ((y - vy) as f32 / vh).clamp(0.02, 0.98)),
        2 => (Edge::Top, ((x - vx) as f32 / vw).clamp(0.02, 0.98)),
        _ => (Edge::Bottom, ((x - vx) as f32 / vw).clamp(0.02, 0.98)),
    }
}

// =========================================================================
// Minimal Pure-Rust COM IDropTarget for Catching Cross-Screen File Drags
// =========================================================================

#[repr(C)]
struct IDropTargetVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    drag_enter: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u64, *mut u32) -> HRESULT,
    drag_over: unsafe extern "system" fn(*mut c_void, u32, u64, *mut u32) -> HRESULT,
    drag_leave: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    drop: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u64, *mut u32) -> HRESULT,
}

#[repr(C)]
struct EdgeDropTarget {
    vtbl: *const IDropTargetVtbl,
    ref_count: AtomicU32,
    hwnd: HWND,
}

static EDGE_DROP_TARGET_VTBL: IDropTargetVtbl = IDropTargetVtbl {
    query_interface: dt_query_interface,
    add_ref: dt_add_ref,
    release: dt_release,
    drag_enter: dt_drag_enter,
    drag_over: dt_drag_over,
    drag_leave: dt_drag_leave,
    drop: dt_drop,
};

unsafe extern "system" fn dt_query_interface(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if riid.is_null() || ppv.is_null() {
        return E_NOINTERFACE;
    }
    let iid = &*riid;
    if guid_eq(iid, &IID_IUNKNOWN) || guid_eq(iid, &IID_IDROPTARGET) {
        dt_add_ref(this);
        *ppv = this;
        S_OK
    } else {
        *ppv = null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn dt_add_ref(this: *mut c_void) -> u32 {
    let obj = &*(this as *const EdgeDropTarget);
    obj.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn dt_release(this: *mut c_void) -> u32 {
    let obj = &*(this as *const EdgeDropTarget);
    let prev = obj.ref_count.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        drop(Box::from_raw(this as *mut EdgeDropTarget));
        0
    } else {
        prev - 1
    }
}

unsafe fn extract_hdrop_paths(p_data_obj: *mut c_void) -> Vec<PathBuf> {
    if p_data_obj.is_null() {
        return Vec::new();
    }
    let vtbl = *(p_data_obj as *const *const *const c_void);
    if vtbl.is_null() {
        return Vec::new();
    }
    // Slot 3 of IDataObject vtable is `GetData(this, pformatetcIn, pmedium) -> HRESULT`.
    let get_data: unsafe extern "system" fn(
        *mut c_void,
        *const FORMATETC,
        *mut STGMEDIUM,
    ) -> HRESULT = std::mem::transmute(*vtbl.add(3));

    let fmt = FORMATETC {
        cfFormat: CF_HDROP_FMT,
        ptd: null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    };
    let mut medium: STGMEDIUM = std::mem::zeroed();
    let hr = get_data(p_data_obj, &fmt, &mut medium);
    if hr < 0 || medium.tymed != TYMED_HGLOBAL as u32 {
        return Vec::new();
    }

    let mut result = Vec::new();
    let hglobal = medium.u.hGlobal;
    if !hglobal.is_null() {
        let hdrop = hglobal as HDROP;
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
    ReleaseStgMedium(&mut medium);
    result
}

unsafe extern "system" fn dt_drag_enter(
    this: *mut c_void,
    p_data_obj: *mut c_void,
    _grf_key_state: u32,
    pt: u64,
    pdw_effect: *mut u32,
) -> HRESULT {
    if !pdw_effect.is_null() {
        *pdw_effect = DROPEFFECT_NONE;
    }
    let obj = &*(this as *const EdgeDropTarget);
    let state = shared_hook_state();

    // Hide the invisible edge strip immediately so Explorer cannot interact further with it.
    state.catcher_visible.store(false, Ordering::Release);
    ShowWindow(obj.hwnd, SW_HIDE);

    let paths = extract_hdrop_paths(p_data_obj);
    if paths.is_empty() {
        // Non-file OLE drag (e.g. browser text/link): suppress catcher until mouse button released.
        state.drag_catch_suppressed.store(true, Ordering::Release);
        return S_OK;
    }

    let now = now_ms();
    let prev = state.last_drag_trigger_ms.swap(now, Ordering::AcqRel);
    if now.saturating_sub(prev) < 350 {
        return S_OK;
    }

    let px = (pt & 0xFFFF_FFFF) as i32;
    let py = ((pt >> 32) & 0xFFFF_FFFF) as i32;
    let edge_idx = state.catcher_edge.load(Ordering::Relaxed);
    let (edge, normalized_pos) = edge_and_norm_from_idx(state, edge_idx, px, py);

    debug!(
        "Cross-screen file drag caught on {:?} edge ({} item(s))",
        edge,
        paths.len()
    );

    // Mark remote drag active BEFORE emitting event, and cancel local Explorer drag cleanly.
    state.remote_file_dragging.store(true, Ordering::Release);
    send_synthetic_escape();
    emit_event(CapturedEvent::EdgeFileDragStart {
        edge,
        normalized_pos,
        paths,
    });

    S_OK
}

unsafe extern "system" fn dt_drag_over(
    _this: *mut c_void,
    _grf_key_state: u32,
    _pt: u64,
    pdw_effect: *mut u32,
) -> HRESULT {
    if !pdw_effect.is_null() {
        *pdw_effect = DROPEFFECT_NONE;
    }
    S_OK
}

unsafe extern "system" fn dt_drag_leave(_this: *mut c_void) -> HRESULT {
    S_OK
}

unsafe extern "system" fn dt_drop(
    _this: *mut c_void,
    _p_data_obj: *mut c_void,
    _grf_key_state: u32,
    _pt: u64,
    pdw_effect: *mut u32,
) -> HRESULT {
    if !pdw_effect.is_null() {
        *pdw_effect = DROPEFFECT_NONE;
    }
    S_OK
}

unsafe extern "system" fn catcher_wnd_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    match msg {
        WM_INPUT => {
            let state = shared_hook_state();
            let mut raw: RAWINPUT = std::mem::zeroed();
            let mut size = size_of::<RAWINPUT>() as u32;
            let got = GetRawInputData(
                l_param as HRAWINPUT,
                RID_INPUT,
                (&mut raw as *mut RAWINPUT) as *mut c_void,
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            );
            if got != u32::MAX
                && raw.header.dwType == RIM_TYPEMOUSE
                && !raw.header.hDevice.is_null()
            {
                let mouse = raw.data.mouse;
                if (mouse.usFlags & MOUSE_MOVE_ABSOLUTE_FLAG) == 0 {
                    // Always refresh raw-input liveness even while local so raw_active is true
                    // on millisecond 0 of entering remote mode (zero duplicate first-frame moves).
                    state.last_raw_input_ms.store(now_ms(), Ordering::Relaxed);
                    if state.captured.load(Ordering::Acquire) {
                        let dx = mouse.lLastX;
                        let dy = mouse.lLastY;
                        if dx != 0 || dy != 0 {
                            if state.native_cursor_mode.load(Ordering::Acquire) {
                                // In native hardware-cursor mode, `WM_MOUSEMOVE` provides the OS-accelerated
                                // absolute position; Raw Input is only used to detect outward boundary push
                                // when `ClipCursor` clamps the hardware cursor at the content rect edge.
                                let l = state.clip_left.load(Ordering::Relaxed);
                                let t = state.clip_top.load(Ordering::Relaxed);
                                let r = state.clip_right.load(Ordering::Relaxed);
                                let b = state.clip_bottom.load(Ordering::Relaxed);
                                let cx = state.native_cur_x.load(Ordering::Relaxed);
                                let cy = state.native_cur_y.load(Ordering::Relaxed);
                                let mut pushed = false;
                                let push_x = if (cx <= l + 1 && dx < 0) || (cx >= r - 2 && dx > 0) {
                                    pushed = true;
                                    let prev = state.edge_push_x.load(Ordering::Relaxed);
                                    let next = if (prev > 0 && dx < 0) || (prev < 0 && dx > 0) {
                                        dx
                                    } else {
                                        (prev + dx).clamp(-2000, 2000)
                                    };
                                    state.edge_push_x.store(next, Ordering::Relaxed);
                                    next
                                } else {
                                    state.edge_push_x.load(Ordering::Relaxed)
                                };
                                let push_y = if (cy <= t + 1 && dy < 0) || (cy >= b - 2 && dy > 0) {
                                    pushed = true;
                                    let prev = state.edge_push_y.load(Ordering::Relaxed);
                                    let next = if (prev > 0 && dy < 0) || (prev < 0 && dy > 0) {
                                        dy
                                    } else {
                                        (prev + dy).clamp(-2000, 2000)
                                    };
                                    state.edge_push_y.store(next, Ordering::Relaxed);
                                    next
                                } else {
                                    state.edge_push_y.load(Ordering::Relaxed)
                                };
                                if pushed {
                                    emit_event(CapturedEvent::HeadlessNativeMove {
                                        x: cx,
                                        y: cy,
                                        push_x,
                                        push_y,
                                    });
                                }
                            } else {
                                emit_event(CapturedEvent::RemoteInput(InputEvent::MouseMoveRel {
                                    dx,
                                    dy,
                                }));
                            }
                        }
                    }
                }
            }
            0
        }
        WM_APP_WARP_ANCHOR => {
            let state = shared_hook_state();
            if state.captured.load(Ordering::Acquire) {
                let ax = state.anchor_x.load(Ordering::Relaxed);
                let ay = state.anchor_y.load(Ordering::Relaxed);
                SetCursorPos(ax, ay);
            }
            0
        }
        WM_APP_EXIT_WARP => {
            let state = shared_hook_state();
            if !state.captured.load(Ordering::Acquire) {
                ClipCursor(null());
                let rx = state.return_x.load(Ordering::Relaxed);
                let ry = state.return_y.load(Ordering::Relaxed);
                SetCursorPos(rx, ry);
            }
            0
        }
        WM_APP_CLIP_CURSOR => {
            let state = shared_hook_state();
            if state.captured.load(Ordering::Acquire)
                && state.native_cursor_mode.load(Ordering::Acquire)
            {
                if state.clip_enabled.load(Ordering::Acquire) {
                    let rect = RECT {
                        left: state.clip_left.load(Ordering::Relaxed),
                        top: state.clip_top.load(Ordering::Relaxed),
                        right: state.clip_right.load(Ordering::Relaxed),
                        bottom: state.clip_bottom.load(Ordering::Relaxed),
                    };
                    ClipCursor(&rect);
                } else {
                    ClipCursor(null());
                }
                if w_param != 0 {
                    let ax = state.anchor_x.load(Ordering::Relaxed);
                    let ay = state.anchor_y.load(Ordering::Relaxed);
                    SetCursorPos(ax, ay);
                }
            }
            0
        }
        WM_APP_UNCLIP_CURSOR => {
            ClipCursor(null());
            0
        }
        WM_APP_SHOW_CATCHER => {
            let state = shared_hook_state();
            if !state.local_left_down.load(Ordering::Acquire)
                || state.captured.load(Ordering::Acquire)
                || state.drag_catch_suppressed.load(Ordering::Acquire)
            {
                state.catcher_visible.store(false, Ordering::Release);
                ShowWindow(hwnd, SW_HIDE);
                return 0;
            }
            let edge_idx = state.catcher_edge.load(Ordering::Relaxed);
            let cx = state.catcher_cursor_x.load(Ordering::Relaxed);
            let cy = state.catcher_cursor_y.load(Ordering::Relaxed);
            let vx = state.vx.load(Ordering::Relaxed);
            let vy = state.vy.load(Ordering::Relaxed);
            let vw = state.vw.load(Ordering::Relaxed).max(1);
            let vh = state.vh.load(Ordering::Relaxed).max(1);
            let max_x = vx + vw - 1;
            let max_y = vy + vh - 1;

            let strip_thick = 14;
            let strip_span = 280;
            let (wx, wy, ww, wh) = match edge_idx {
                0 => {
                    let h = strip_span.min(vh);
                    let y = (cy - h / 2).clamp(vy, vy + vh - h);
                    (vx, y, strip_thick, h)
                }
                1 => {
                    let h = strip_span.min(vh);
                    let y = (cy - h / 2).clamp(vy, vy + vh - h);
                    (max_x - strip_thick + 1, y, strip_thick, h)
                }
                2 => {
                    let w = strip_span.min(vw);
                    let x = (cx - w / 2).clamp(vx, vx + vw - w);
                    (x, vy, w, strip_thick)
                }
                _ => {
                    let w = strip_span.min(vw);
                    let x = (cx - w / 2).clamp(vx, vx + vw - w);
                    (x, max_y - strip_thick + 1, w, strip_thick)
                }
            };
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                wx,
                wy,
                ww,
                wh,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            state.catcher_visible.store(true, Ordering::Release);
            0
        }
        WM_APP_HIDE_CATCHER => {
            let state = shared_hook_state();
            state.catcher_visible.store(false, Ordering::Release);
            ShowWindow(hwnd, SW_HIDE);
            0
        }
        WM_DISPLAYCHANGE => {
            let state = shared_hook_state();
            refresh_hook_screen_bounds(state);
            emit_event(CapturedEvent::ScreenChanged);
            0
        }
        WM_TIMER if w_param == HOST_WATCHDOG_TIMER_ID => {
            let state = shared_hook_state();
            if state.captured.load(Ordering::Acquire) {
                return 0;
            }
            let now = now_ms();
            if now.saturating_sub(state.wd_last_bounds_ms.load(Ordering::Relaxed)) >= 2_000 {
                state.wd_last_bounds_ms.store(now, Ordering::Relaxed);
                if refresh_hook_screen_bounds(state) {
                    emit_event(CapturedEvent::ScreenChanged);
                }
            }
            let phys_left = is_left_button_down();
            if !phys_left && state.local_left_down.swap(false, Ordering::AcqRel) {
                state.drag_catch_suppressed.store(false, Ordering::Release);
                post_hide_catcher(state);
            }

            let mut pt = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut pt) != 0 {
                let prev_x = state.wd_last_pos_x.swap(pt.x, Ordering::Relaxed);
                let prev_y = state.wd_last_pos_y.swap(pt.y, Ordering::Relaxed);
                let moved = prev_x != i32::MIN && (pt.x != prev_x || pt.y != prev_y);
                let hook_silent_ms =
                    now.saturating_sub(state.last_mouse_hook_ms.load(Ordering::Relaxed));

                if moved && hook_silent_ms >= 400 {
                    if is_foreground_window_elevated_blocked() {
                        if !phys_left && detect_near_connected_edge(state, pt.x, pt.y, 2).is_some()
                        {
                            let last_notice =
                                state.wd_last_uipi_notice_ms.load(Ordering::Relaxed);
                            if now.saturating_sub(last_notice) >= 12_000 {
                                state.wd_last_uipi_notice_ms.store(now, Ordering::Relaxed);
                                emit_event(CapturedEvent::ElevatedForegroundBlocked);
                            }
                        }
                    } else {
                        let last_re = state.wd_last_reinstall_ms.load(Ordering::Relaxed);
                        if now.saturating_sub(last_re) >= 2_000 {
                            state.wd_last_reinstall_ms.store(now, Ordering::Relaxed);
                            reinstall_low_level_hooks(state);
                        }
                        if !phys_left {
                            emit_event(CapturedEvent::LocalMouseMove { x: pt.x, y: pt.y });
                        }
                    }
                } else if !phys_left
                    && hook_silent_ms >= 25
                    && detect_near_connected_edge(state, pt.x, pt.y, 2).is_some()
                {
                    if is_foreground_window_elevated_blocked() {
                        let last_notice = state.wd_last_uipi_notice_ms.load(Ordering::Relaxed);
                        if now.saturating_sub(last_notice) >= 12_000 {
                            state.wd_last_uipi_notice_ms.store(now, Ordering::Relaxed);
                            emit_event(CapturedEvent::ElevatedForegroundBlocked);
                        }
                    } else {
                        emit_event(CapturedEvent::LocalMouseMove { x: pt.x, y: pt.y });
                    }
                }
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

unsafe fn reinstall_low_level_hooks(state: &HookSharedState) {
    let hmod = GetModuleHandleW(null());
    let old_m = state.mouse_hook_handle.swap(0, Ordering::AcqRel) as HHOOK;
    if !old_m.is_null() {
        UnhookWindowsHookEx(old_m);
    }
    let old_k = state.kb_hook_handle.swap(0, Ordering::AcqRel) as HHOOK;
    if !old_k.is_null() {
        UnhookWindowsHookEx(old_k);
    }
    let new_m = SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), hmod, 0);
    let new_k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), hmod, 0);
    if !new_m.is_null() {
        state
            .mouse_hook_handle
            .store(new_m as isize, Ordering::Release);
    }
    if !new_k.is_null() {
        state.kb_hook_handle.store(new_k as isize, Ordering::Release);
    }
    state.last_mouse_hook_ms.store(now_ms(), Ordering::Relaxed);
    tracing::warn!(
        target: "crosslink_audit",
        event = "input.hooks_reinstalled",
        mouse_ok = !new_m.is_null(),
        kb_ok = !new_k.is_null()
    );
    warn!(
        "Win32 low-level hooks reinstalled by watchdog (mouse_ok={}, kb_ok={})",
        !new_m.is_null(),
        !new_k.is_null()
    );
}

unsafe fn create_edge_catcher_window(
    hmod: *mut c_void,
    ole_ok: bool,
) -> Option<(HWND, *mut EdgeDropTarget)> {
    let class_name: Vec<u16> = "CrossLinkEdgeDropCatcher\0".encode_utf16().collect();
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(catcher_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hmod,
        hIcon: null_mut(),
        hCursor: null_mut(),
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
    };
    RegisterClassW(&wc);

    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
        class_name.as_ptr(),
        class_name.as_ptr(),
        WS_POPUP,
        0,
        0,
        14,
        280,
        null_mut(),
        null_mut(),
        hmod,
        null_mut(),
    );
    if hwnd.is_null() {
        warn!("Failed to create invisible edge drop-catcher / raw-input window");
        return None;
    }

    // Alpha = 1/255: completely invisible to the eye while still receiving OLE DragEnter hit-tests.
    SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
    ShowWindow(hwnd, SW_HIDE);

    // Register background Raw Input mouse sink (`WM_INPUT`) for drift-free, race-free hardware deltas.
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01, // HID_USAGE_PAGE_GENERIC
        usUsage: 0x02,     // HID_USAGE_GENERIC_MOUSE
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: hwnd,
    };
    let raw_ok = RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) != 0;
    shared_hook_state()
        .raw_input_registered
        .store(raw_ok, Ordering::Release);
    if raw_ok {
        debug!("Win32 Raw Input (WM_INPUT) relative mouse sink registered");
    } else {
        tracing::warn!(target: "crosslink_audit", event = "input.raw_fallback");
        warn!("RegisterRawInputDevices failed; falling back to live-GetCursorPos LL hook deltas");
    }

    let mut target_ptr: *mut EdgeDropTarget = null_mut();
    if ole_ok {
        let target = Box::into_raw(Box::new(EdgeDropTarget {
            vtbl: &EDGE_DROP_TARGET_VTBL,
            ref_count: AtomicU32::new(1),
            hwnd,
        }));
        let hr = RegisterDragDrop(hwnd, target as *mut c_void);
        if hr < 0 {
            tracing::warn!(target: "crosslink_audit", event = "drag.registration_failed", code = hr);
            warn!("RegisterDragDrop failed with HRESULT 0x{:08x}", hr as u32);
            dt_release(target as *mut c_void);
        } else {
            target_ptr = target;
        }
    }

    Some((hwnd, target_ptr))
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
        state.last_mouse_hook_ms.store(now_ms(), Ordering::Relaxed);
        let captured = state.captured.load(Ordering::Acquire);
        let msg = w_param as u32;

        if !captured {
            match msg {
                WM_LBUTTONDOWN => {
                    state.local_left_down.store(true, Ordering::Release);
                    state.drag_catch_suppressed.store(false, Ordering::Release);
                }
                WM_LBUTTONUP => {
                    state.local_left_down.store(false, Ordering::Release);
                    state.drag_catch_suppressed.store(false, Ordering::Release);
                    post_hide_catcher(state);
                    // Safety net: if the user released LButton during the tiny window between
                    // `dt_drag_enter` arming `remote_file_dragging` and `enter_remote_mode`,
                    // emit `EdgeFileDragDrop` so the drop never stalls!
                    if state.remote_file_dragging.swap(false, Ordering::AcqRel) {
                        emit_event(CapturedEvent::EdgeFileDragDrop);
                    }
                }
                WM_MOUSEMOVE => {
                    let mut holding_left = state.local_left_down.load(Ordering::Acquire);
                    // Self-heal immediately if `WM_LBUTTONUP` was missed across a minimize /
                    // elevated-window / UAC transition so `LocalMouseMove` never stalls.
                    if holding_left && !is_left_button_down() {
                        state.local_left_down.store(false, Ordering::Release);
                        state.drag_catch_suppressed.store(false, Ordering::Release);
                        post_hide_catcher(state);
                        holding_left = false;
                    }
                    if holding_left {
                        if !state.drag_catch_suppressed.load(Ordering::Acquire) {
                            if let Some(edge_idx) =
                                detect_near_connected_edge(state, info.pt.x, info.pt.y, 18)
                            {
                                state.catcher_edge.store(edge_idx, Ordering::Relaxed);
                                state.catcher_cursor_x.store(info.pt.x, Ordering::Relaxed);
                                state.catcher_cursor_y.store(info.pt.y, Ordering::Relaxed);
                                let already_vis = state.catcher_visible.load(Ordering::Acquire);
                                let lx = state.catcher_last_x.load(Ordering::Relaxed);
                                let ly = state.catcher_last_y.load(Ordering::Relaxed);
                                if !already_vis
                                    || (info.pt.x - lx).abs() > 50
                                    || (info.pt.y - ly).abs() > 50
                                {
                                    state.catcher_last_x.store(info.pt.x, Ordering::Relaxed);
                                    state.catcher_last_y.store(info.pt.y, Ordering::Relaxed);
                                    let raw = state.catcher_hwnd.load(Ordering::Acquire);
                                    if raw != 0 {
                                        PostMessageW(raw as HWND, WM_APP_SHOW_CATCHER, 0, 0);
                                    }
                                }
                            } else if state.catcher_visible.load(Ordering::Acquire)
                                && detect_near_connected_edge(state, info.pt.x, info.pt.y, 36)
                                    .is_none()
                            {
                                post_hide_catcher(state);
                            }
                        }
                        // Suppress normal edge-crossing while left button is held so window snapping
                        // doesn't jump screens and OLE IDropTarget has a race-free runway for files.
                    } else {
                        emit_event(CapturedEvent::LocalMouseMove {
                            x: info.pt.x,
                            y: info.pt.y,
                        });
                    }
                }
                _ => {}
            }
            return CallNextHookEx(null_mut(), n_code, w_param, l_param);
        }

        // Captured remote mode:
        // - In headless native-cursor mode, pass `WM_MOUSEMOVE` straight through to Windows so the
        //   OS hardware cursor moves at 0ms latency with native acceleration & refresh rate, while
        //   all clicks, wheels, and keyboard events remain globally swallowed and forwarded.
        // - In standard multi-monitor remote mode, swallow `WM_MOUSEMOVE` (`return 1`) and stream
        //   relative Raw Input deltas (`WM_INPUT`).
        match msg {
            WM_MOUSEMOVE => {
                if state.native_cursor_mode.load(Ordering::Acquire) {
                    let l = state.clip_left.load(Ordering::Relaxed);
                    let t = state.clip_top.load(Ordering::Relaxed);
                    let r = state.clip_right.load(Ordering::Relaxed).max(l + 2);
                    let b = state.clip_bottom.load(Ordering::Relaxed).max(t + 2);
                    let cx = info.pt.x.clamp(l, r - 1);
                    let cy = info.pt.y.clamp(t, b - 1);
                    state.native_cur_x.store(cx, Ordering::Relaxed);
                    state.native_cur_y.store(cy, Ordering::Relaxed);

                    let ov_x = if info.pt.x < l {
                        info.pt.x - l
                    } else if info.pt.x > r - 1 {
                        info.pt.x - (r - 1)
                    } else {
                        0
                    };
                    let ov_y = if info.pt.y < t {
                        info.pt.y - t
                    } else if info.pt.y > b - 1 {
                        info.pt.y - (b - 1)
                    } else {
                        0
                    };

                    let push_x = if cx > l + 2 && cx < r - 3 {
                        state.edge_push_x.store(0, Ordering::Relaxed);
                        0
                    } else if ov_x != 0 {
                        let prev = state.edge_push_x.load(Ordering::Relaxed);
                        let next = if (prev > 0 && ov_x < 0) || (prev < 0 && ov_x > 0) {
                            ov_x
                        } else {
                            (prev + ov_x).clamp(-2000, 2000)
                        };
                        state.edge_push_x.store(next, Ordering::Relaxed);
                        next
                    } else {
                        state.edge_push_x.load(Ordering::Relaxed)
                    };

                    let push_y = if cy > t + 2 && cy < b - 3 {
                        state.edge_push_y.store(0, Ordering::Relaxed);
                        0
                    } else if ov_y != 0 {
                        let prev = state.edge_push_y.load(Ordering::Relaxed);
                        let next = if (prev > 0 && ov_y < 0) || (prev < 0 && ov_y > 0) {
                            ov_y
                        } else {
                            (prev + ov_y).clamp(-2000, 2000)
                        };
                        state.edge_push_y.store(next, Ordering::Relaxed);
                        next
                    } else {
                        state.edge_push_y.load(Ordering::Relaxed)
                    };

                    emit_event(CapturedEvent::HeadlessNativeMove {
                        x: cx,
                        y: cy,
                        push_x,
                        push_y,
                    });
                    return CallNextHookEx(null_mut(), n_code, w_param, l_param);
                }

                let raw_active = state.raw_input_registered.load(Ordering::Acquire)
                    && now_ms().saturating_sub(state.last_raw_input_ms.load(Ordering::Relaxed))
                        < 120;
                if !raw_active {
                    let mut cur = POINT { x: 0, y: 0 };
                    if GetCursorPos(&mut cur) != 0 {
                        let dx = info.pt.x - cur.x;
                        let dy = info.pt.y - cur.y;
                        let elapsed = now_ms()
                            .saturating_sub(state.capture_entered_ms.load(Ordering::Relaxed));
                        if !(elapsed < 60 && (dx.abs() > 240 || dy.abs() > 240))
                            && (dx != 0 || dy != 0)
                        {
                            emit_event(CapturedEvent::RemoteInput(InputEvent::MouseMoveRel {
                                dx,
                                dy,
                            }));
                        }
                    }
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
                state.local_left_down.store(false, Ordering::Release);
                if state.remote_file_dragging.swap(false, Ordering::AcqRel) {
                    emit_event(CapturedEvent::EdgeFileDragDrop);
                    return 1;
                }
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

        // Track modifier state for instant fail-safe unlock (`Ctrl+Alt+Esc`), edge gate, & hotkeys.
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

        let ctrl = state.ctrl_down.load(Ordering::Relaxed);
        let alt = state.alt_down.load(Ordering::Relaxed);
        let shift = state.shift_down.load(Ordering::Relaxed);
        let meta = state.meta_down.load(Ordering::Relaxed);

        // Customizable global screenshot hotkey (works seamlessly in both local & remote focus).
        if pressed
            && !code.is_modifier()
            && HotkeySpec::matches_packed(
                state.snip_hotkey_packed.load(Ordering::Relaxed),
                ctrl,
                alt,
                shift,
                meta,
                code,
            )
        {
            emit_event(CapturedEvent::HotkeyTriggered(GlobalHotkey::TriggerSnip));
            return 1;
        }

        if pressed && ctrl && alt {
            match code {
                KeyCode::Escape => {
                    if state.captured.swap(false, Ordering::AcqRel) {
                        state.native_cursor_mode.store(false, Ordering::SeqCst);
                        state.edge_push_x.store(0, Ordering::Relaxed);
                        state.edge_push_y.store(0, Ordering::Relaxed);
                        state.remote_file_dragging.store(false, Ordering::Release);
                        ClipCursor(null());
                        emit_event(CapturedEvent::EmergencyRelease);
                        return 1;
                    }
                }
                KeyCode::KeyV => {
                    emit_event(CapturedEvent::HotkeyTriggered(
                        GlobalHotkey::OpenClipboardVault,
                    ));
                    return 1;
                }
                KeyCode::KeyB => {
                    emit_event(CapturedEvent::HotkeyTriggered(GlobalHotkey::HandoffBeam));
                    return 1;
                }
                KeyCode::KeyF => {
                    emit_event(CapturedEvent::HotkeyTriggered(GlobalHotkey::FindCursorSonar));
                    return 1;
                }
                KeyCode::KeyL => {
                    emit_event(CapturedEvent::HotkeyTriggered(GlobalHotkey::SyncLockAll));
                    return 1;
                }
                _ => {}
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
        post_hide_catcher(state);
        state.native_cursor_mode.store(false, Ordering::SeqCst);
        state.edge_push_x.store(0, Ordering::Relaxed);
        state.edge_push_y.store(0, Ordering::Relaxed);
        state.anchor_x.store(anchor_x, Ordering::Relaxed);
        state.anchor_y.store(anchor_y, Ordering::Relaxed);
        state.capture_entered_ms.store(now_ms(), Ordering::Relaxed);
        // CRITICAL: set `captured = true` BEFORE warping so no in-flight `WH_MOUSE_LL` callback
        // can race and pull the physical cursor back to the screen edge!
        state.captured.store(true, Ordering::SeqCst);
        unsafe {
            ClipCursor(null());
            SetCursorPos(anchor_x, anchor_y);
            let raw = state.catcher_hwnd.load(Ordering::Acquire);
            if raw != 0 {
                PostMessageW(raw as HWND, WM_APP_UNCLIP_CURSOR, 0, 0);
                PostMessageW(raw as HWND, WM_APP_WARP_ANCHOR, 0, 0);
            }
        }
    }

    fn enter_headless_native_cursor(
        &self,
        entry_x: i32,
        entry_y: i32,
        clip_rect: (i32, i32, i32, i32),
    ) -> bool {
        self.enter_headless_native_cursor_ex(entry_x, entry_y, clip_rect, true)
    }

    fn enter_headless_native_cursor_ex(
        &self,
        entry_x: i32,
        entry_y: i32,
        outer_bounds: (i32, i32, i32, i32),
        apply_clip: bool,
    ) -> bool {
        let (l, t, r, b) = outer_bounds;
        if r <= l + 1 || b <= t + 1 {
            return false;
        }
        let ex = entry_x.clamp(l, r - 1);
        let ey = entry_y.clamp(t, b - 1);
        let state = shared_hook_state();
        post_hide_catcher(state);
        state.clip_enabled.store(apply_clip, Ordering::Release);
        state.clip_left.store(l, Ordering::Relaxed);
        state.clip_top.store(t, Ordering::Relaxed);
        state.clip_right.store(r, Ordering::Relaxed);
        state.clip_bottom.store(b, Ordering::Relaxed);
        state.anchor_x.store(ex, Ordering::Relaxed);
        state.anchor_y.store(ey, Ordering::Relaxed);
        state.native_cur_x.store(ex, Ordering::Relaxed);
        state.native_cur_y.store(ey, Ordering::Relaxed);
        state.edge_push_x.store(0, Ordering::Relaxed);
        state.edge_push_y.store(0, Ordering::Relaxed);
        state.capture_entered_ms.store(now_ms(), Ordering::Relaxed);
        state.native_cursor_mode.store(true, Ordering::SeqCst);
        state.captured.store(true, Ordering::SeqCst);
        unsafe {
            if apply_clip {
                let rect = RECT {
                    left: l,
                    top: t,
                    right: r,
                    bottom: b,
                };
                ClipCursor(&rect);
            } else {
                ClipCursor(null());
            }
            SetCursorPos(ex, ey);
            let raw = state.catcher_hwnd.load(Ordering::Acquire);
            if raw != 0 {
                PostMessageW(raw as HWND, WM_APP_CLIP_CURSOR, 1, 0);
            }
        }
        true
    }

    fn update_headless_clip_rect(&self, clip_rect: (i32, i32, i32, i32)) {
        self.update_headless_clip_rect_ex(clip_rect, true);
    }

    fn update_headless_clip_rect_ex(&self, outer_bounds: (i32, i32, i32, i32), apply_clip: bool) {
        let (l, t, r, b) = outer_bounds;
        if r <= l + 1 || b <= t + 1 {
            return;
        }
        let state = shared_hook_state();
        state.clip_enabled.store(apply_clip, Ordering::Release);
        state.clip_left.store(l, Ordering::Relaxed);
        state.clip_top.store(t, Ordering::Relaxed);
        state.clip_right.store(r, Ordering::Relaxed);
        state.clip_bottom.store(b, Ordering::Relaxed);
        if state.captured.load(Ordering::Acquire)
            && state.native_cursor_mode.load(Ordering::Acquire)
        {
            unsafe {
                if apply_clip {
                    let rect = RECT {
                        left: l,
                        top: t,
                        right: r,
                        bottom: b,
                    };
                    ClipCursor(&rect);
                } else {
                    ClipCursor(null());
                }
                let raw = state.catcher_hwnd.load(Ordering::Acquire);
                if raw != 0 {
                    PostMessageW(raw as HWND, WM_APP_CLIP_CURSOR, 0, 0);
                }
            }
        }
    }

    fn exit_remote_mode(&self, return_x: i32, return_y: i32) {
        let state = shared_hook_state();
        let phys_left_down = is_left_button_down();
        state.return_x.store(return_x, Ordering::Relaxed);
        state.return_y.store(return_y, Ordering::Relaxed);
        state.native_cursor_mode.store(false, Ordering::SeqCst);
        state.edge_push_x.store(0, Ordering::Relaxed);
        state.edge_push_y.store(0, Ordering::Relaxed);
        state.captured.store(false, Ordering::SeqCst);
        state.remote_file_dragging.store(false, Ordering::Release);
        // Preserve actual physical LButton state! When returning to Host while carrying a Pin or
        // File from Client -> Host, keeping `local_left_down = true` prevents `LocalMouseMove`
        // from bouncing focus back to Client, and suppressing the Host OLE catcher prevents
        // re-catching the incoming drag until the user releases the mouse button.
        state.local_left_down.store(phys_left_down, Ordering::Release);
        state
            .drag_catch_suppressed
            .store(phys_left_down, Ordering::Release);
        post_hide_catcher(state);
        unsafe {
            ClipCursor(null());
            SetCursorPos(return_x, return_y);
            let raw = state.catcher_hwnd.load(Ordering::Acquire);
            if raw != 0 {
                PostMessageW(raw as HWND, WM_APP_UNCLIP_CURSOR, 0, 0);
                PostMessageW(raw as HWND, WM_APP_EXIT_WARP, 0, 0);
            }
        }
    }

    fn is_remote_captured(&self) -> bool {
        shared_hook_state().captured.load(Ordering::Acquire)
    }

    fn set_connected_edges(&self, edges: [bool; 4]) {
        let state = shared_hook_state();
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
        state.connected_edges_mask.store(mask, Ordering::Relaxed);
        refresh_hook_screen_bounds(state);
        if mask == 0 {
            post_hide_catcher(state);
        }
    }

    fn set_remote_file_dragging(&self, active: bool) {
        shared_hook_state()
            .remote_file_dragging
            .store(active, Ordering::Release);
    }

    fn active_modifiers(&self) -> ModifierState {
        let s = shared_hook_state();
        ModifierState {
            ctrl: s.ctrl_down.load(Ordering::Relaxed),
            alt: s.alt_down.load(Ordering::Relaxed),
            shift: s.shift_down.load(Ordering::Relaxed),
        }
    }

    fn set_snip_hotkey(&self, spec: Option<HotkeySpec>) {
        shared_hook_state()
            .snip_hotkey_packed
            .store(HotkeySpec::pack(spec), Ordering::Relaxed);
    }

    fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let state = shared_hook_state();
        state.native_cursor_mode.store(false, Ordering::SeqCst);
        state.edge_push_x.store(0, Ordering::Relaxed);
        state.edge_push_y.store(0, Ordering::Relaxed);
        state.captured.store(false, Ordering::Release);
        unsafe {
            ClipCursor(null());
        }
        state.remote_file_dragging.store(false, Ordering::Release);
        state.local_left_down.store(false, Ordering::Release);
        state.connected_edges_mask.store(0, Ordering::Relaxed);
        post_hide_catcher(state);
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
    disable_background_power_throttling();
    let (tx, rx) = mpsc::sync_channel::<CapturedEvent>(4096);
    {
        let state = shared_hook_state();
        let now = now_ms();
        state.captured.store(false, Ordering::Release);
        state.native_cursor_mode.store(false, Ordering::Release);
        state.edge_push_x.store(0, Ordering::Relaxed);
        state.edge_push_y.store(0, Ordering::Relaxed);
        unsafe {
            ClipCursor(null());
        }
        state.mouse_hook_handle.store(0, Ordering::Release);
        state.kb_hook_handle.store(0, Ordering::Release);
        state.last_mouse_hook_ms.store(now, Ordering::Relaxed);
        state.wd_last_pos_x.store(i32::MIN, Ordering::Relaxed);
        state.wd_last_pos_y.store(i32::MIN, Ordering::Relaxed);
        state.wd_last_bounds_ms.store(now, Ordering::Relaxed);
        state.wd_last_reinstall_ms.store(0, Ordering::Relaxed);
        state.wd_last_uipi_notice_ms.store(0, Ordering::Relaxed);
        state.ctrl_down.store(false, Ordering::Relaxed);
        state.alt_down.store(false, Ordering::Relaxed);
        state.shift_down.store(false, Ordering::Relaxed);
        state.meta_down.store(false, Ordering::Relaxed);
        state.local_left_down.store(false, Ordering::Release);
        state.remote_file_dragging.store(false, Ordering::Release);
        state.drag_catch_suppressed.store(false, Ordering::Release);
        refresh_hook_screen_bounds(state);
        *state.tx.lock() = Some(tx);
    }

    let thread_id = Arc::new(AtomicU32::new(0));
    let thread_id_clone = thread_id.clone();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();

    thread::Builder::new()
        .name("crosslink-win32-hooks".to_string())
        .spawn(move || unsafe {
            // Keep the Win32 low-level hook pump at high scheduling priority so Windows 11
            // background throttling never starves `WH_MOUSE_LL` past `LowLevelHooksTimeout`.
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            let tid = GetCurrentThreadId();
            thread_id_clone.store(tid, Ordering::Release);

            // Initialize OLE STA & hidden message window (handles Raw Input WM_INPUT + OLE CF_HDROP).
            let ole_ok = OleInitialize(null_mut()) >= 0;
            let hmod = GetModuleHandleW(null());
            let catcher = create_edge_catcher_window(hmod, ole_ok);
            if let Some((hwnd, _)) = catcher {
                shared_hook_state()
                    .catcher_hwnd
                    .store(hwnd as isize, Ordering::Release);
            }

            let mouse_hook: HHOOK =
                SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), hmod, 0);
            if mouse_hook.is_null() {
                if let Some((hwnd, target)) = catcher {
                    shared_hook_state().catcher_hwnd.store(0, Ordering::Release);
                    shared_hook_state()
                        .raw_input_registered
                        .store(false, Ordering::Release);
                    if !target.is_null() {
                        let _ = RevokeDragDrop(hwnd);
                        dt_release(target as *mut c_void);
                    }
                    DestroyWindow(hwnd);
                }
                if ole_ok {
                    OleUninitialize();
                }
                let _ = ready_tx.send(Err("SetWindowsHookExW(WH_MOUSE_LL) failed".to_string()));
                return;
            }
            let kb_hook: HHOOK =
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), hmod, 0);
            if kb_hook.is_null() {
                UnhookWindowsHookEx(mouse_hook);
                if let Some((hwnd, target)) = catcher {
                    shared_hook_state().catcher_hwnd.store(0, Ordering::Release);
                    shared_hook_state()
                        .raw_input_registered
                        .store(false, Ordering::Release);
                    if !target.is_null() {
                        let _ = RevokeDragDrop(hwnd);
                        dt_release(target as *mut c_void);
                    }
                    DestroyWindow(hwnd);
                }
                if ole_ok {
                    OleUninitialize();
                }
                let _ = ready_tx.send(Err("SetWindowsHookExW(WH_KEYBOARD_LL) failed".to_string()));
                return;
            }

            {
                let st = shared_hook_state();
                st.mouse_hook_handle
                    .store(mouse_hook as isize, Ordering::Release);
                st.kb_hook_handle.store(kb_hook as isize, Ordering::Release);
                st.last_mouse_hook_ms.store(now_ms(), Ordering::Relaxed);
            }
            if let Some((hwnd, _)) = catcher {
                SetTimer(hwnd, HOST_WATCHDOG_TIMER_ID, 40, None);
            }

            debug!("Win32 low-level hooks, Raw Input (WM_INPUT), watchdog & OLE edge catcher active (tid={tid})");
            let _ = ready_tx.send(Ok(()));

            let mut msg = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            {
                let st = shared_hook_state();
                let mh = st.mouse_hook_handle.swap(0, Ordering::AcqRel) as HHOOK;
                if !mh.is_null() {
                    UnhookWindowsHookEx(mh);
                }
                let kh = st.kb_hook_handle.swap(0, Ordering::AcqRel) as HHOOK;
                if !kh.is_null() {
                    UnhookWindowsHookEx(kh);
                }
            }
            if let Some((hwnd, target)) = catcher {
                KillTimer(hwnd, HOST_WATCHDOG_TIMER_ID);
                shared_hook_state().catcher_hwnd.store(0, Ordering::Release);
                shared_hook_state()
                    .raw_input_registered
                    .store(false, Ordering::Release);
                shared_hook_state()
                    .catcher_visible
                    .store(false, Ordering::Release);
                if !target.is_null() {
                    let _ = RevokeDragDrop(hwnd);
                    dt_release(target as *mut c_void);
                }
                DestroyWindow(hwnd);
            }
            if ole_ok {
                OleUninitialize();
            }
            debug!("Win32 low-level hooks & OLE edge catcher cleaned up");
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

struct CachedScreen {
    info: ScreenInfo,
    updated_at: Instant,
}

struct WindowsInjector {
    pressed_keys: Mutex<HashSet<KeyCode>>,
    pressed_buttons: Mutex<HashSet<MouseButton>>,
    cached_screen: Mutex<CachedScreen>,
}

impl WindowsInjector {
    /// Zero-IPC hot-path screen geometry lookup (refreshed at most once every 2 seconds).
    fn cached_screen_bounds(&self) -> (i32, i32, i32, i32) {
        let mut guard = self.cached_screen.lock();
        if guard.updated_at.elapsed() >= Duration::from_secs(2) {
            guard.info = get_screen_info();
            guard.updated_at = Instant::now();
        }
        (
            guard.info.virtual_x,
            guard.info.virtual_y,
            guard.info.virtual_width,
            guard.info.virtual_height,
        )
    }

    fn refresh_screen_info(&self) -> ScreenInfo {
        let info = get_screen_info();
        let mut guard = self.cached_screen.lock();
        guard.info = info.clone();
        guard.updated_at = Instant::now();
        info
    }

    fn send_mouse_input(&self, mi: MOUSEINPUT) -> Result<(), InputError> {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi },
        };
        let sent = unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
        if sent == 0 {
            tracing::trace!(target: "crosslink_count", mouse_blocked = 1u64);
            warn!("SendInput(MOUSE) returned 0 (possibly blocked by UIPI)");
        }
        Ok(())
    }

    fn send_key_raw(&self, code: KeyCode, pressed: bool) -> Result<(), InputError> {
        // Explicit Win32 Virtual-Key codes for modifier keys, media keys, CapsLock, and Pause
        // so Windows system shortcuts (Win+D/E/L/V, Alt+Tab, Ctrl+Shift/Space IME, Shift IME,
        // CapsLock toggle, media keys) work identically to a physical Windows keyboard.
        let explicit_vk: Option<(u16, bool)> = match code {
            KeyCode::ShiftLeft => Some((0xA0, false)),   // VK_LSHIFT
            KeyCode::ShiftRight => Some((0xA1, false)),  // VK_RSHIFT
            KeyCode::ControlLeft => Some((0xA2, false)), // VK_LCONTROL
            KeyCode::ControlRight => Some((0xA3, true)), // VK_RCONTROL
            KeyCode::AltLeft => Some((0xA4, false)),     // VK_LMENU
            KeyCode::AltRight => Some((0xA5, true)),     // VK_RMENU
            KeyCode::MetaLeft => Some((0x5B, true)),     // VK_LWIN
            KeyCode::MetaRight => Some((0x5C, true)),    // VK_RWIN
            KeyCode::CapsLock => Some((0x14, false)),    // VK_CAPITAL
            KeyCode::Pause => Some((0x13, false)),       // VK_PAUSE
            KeyCode::VolumeMute => Some((0xAD, true)),   // VK_VOLUME_MUTE
            KeyCode::VolumeDown => Some((0xAE, true)),   // VK_VOLUME_DOWN
            KeyCode::VolumeUp => Some((0xAF, true)),     // VK_VOLUME_UP
            KeyCode::MediaNextTrack => Some((0xB0, true)),
            KeyCode::MediaPrevTrack => Some((0xB1, true)),
            KeyCode::MediaPlayPause => Some((0xB3, true)),
            _ => None,
        };

        let ki = if let Some((vk, extended)) = explicit_vk {
            let scan = code.to_windows_scancode().map(|(s, _)| s).unwrap_or(0);
            let mut flags = 0u32;
            if extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            if !pressed {
                flags |= KEYEVENTF_KEYUP;
            }
            KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            }
        } else {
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
            KEYBDINPUT {
                wVk: 0,
                wScan: scancode,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            }
        };

        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        };
        let sent = unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
        if sent == 0 {
            tracing::trace!(target: "crosslink_count", keyboard_blocked = 1u64);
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
                unsafe {
                    let mut pt = POINT { x: 0, y: 0 };
                    if GetCursorPos(&mut pt) != 0 {
                        let (min_x, min_y, vw, vh) = self.cached_screen_bounds();
                        let max_x = min_x + (vw - 1).max(1);
                        let max_y = min_y + (vh - 1).max(1);
                        let nx = (pt.x + dx).clamp(min_x, max_x);
                        let ny = (pt.y + dy).clamp(min_y, max_y);
                        let abs_x = (((nx - min_x) as f64) * 65535.0 / (vw - 1).max(1) as f64)
                            .round() as i32;
                        let abs_y = (((ny - min_y) as f64) * 65535.0 / (vh - 1).max(1) as f64)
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
                        mouseData: dy as u32,
                        dwFlags: MOUSEEVENTF_WHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    })?;
                }
                if dx != 0 {
                    self.send_mouse_input(MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: dx as u32,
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
        let screen = self.refresh_screen_info();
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
        self.refresh_screen_info()
    }
}

pub fn create_injector() -> Result<Box<dyn InputInjector>, InputError> {
    Ok(Box::new(WindowsInjector {
        pressed_keys: Mutex::new(HashSet::new()),
        pressed_buttons: Mutex::new(HashSet::new()),
        cached_screen: Mutex::new(CachedScreen {
            info: get_screen_info(),
            updated_at: Instant::now(),
        }),
    }))
}

fn keycode_to_win_hotkey_vk(code: KeyCode) -> Option<u32> {
    Some(match code {
        KeyCode::KeyA => b'A' as u32,
        KeyCode::KeyB => b'B' as u32,
        KeyCode::KeyC => b'C' as u32,
        KeyCode::KeyD => b'D' as u32,
        KeyCode::KeyE => b'E' as u32,
        KeyCode::KeyF => b'F' as u32,
        KeyCode::KeyG => b'G' as u32,
        KeyCode::KeyH => b'H' as u32,
        KeyCode::KeyI => b'I' as u32,
        KeyCode::KeyJ => b'J' as u32,
        KeyCode::KeyK => b'K' as u32,
        KeyCode::KeyL => b'L' as u32,
        KeyCode::KeyM => b'M' as u32,
        KeyCode::KeyN => b'N' as u32,
        KeyCode::KeyO => b'O' as u32,
        KeyCode::KeyP => b'P' as u32,
        KeyCode::KeyQ => b'Q' as u32,
        KeyCode::KeyR => b'R' as u32,
        KeyCode::KeyS => b'S' as u32,
        KeyCode::KeyT => b'T' as u32,
        KeyCode::KeyU => b'U' as u32,
        KeyCode::KeyV => b'V' as u32,
        KeyCode::KeyW => b'W' as u32,
        KeyCode::KeyX => b'X' as u32,
        KeyCode::KeyY => b'Y' as u32,
        KeyCode::KeyZ => b'Z' as u32,
        KeyCode::Digit0 => b'0' as u32,
        KeyCode::Digit1 => b'1' as u32,
        KeyCode::Digit2 => b'2' as u32,
        KeyCode::Digit3 => b'3' as u32,
        KeyCode::Digit4 => b'4' as u32,
        KeyCode::Digit5 => b'5' as u32,
        KeyCode::Digit6 => b'6' as u32,
        KeyCode::Digit7 => b'7' as u32,
        KeyCode::Digit8 => b'8' as u32,
        KeyCode::Digit9 => b'9' as u32,
        KeyCode::F1 => 0x70,
        KeyCode::F2 => 0x71,
        KeyCode::F3 => 0x72,
        KeyCode::F4 => 0x73,
        KeyCode::F5 => 0x74,
        KeyCode::F6 => 0x75,
        KeyCode::F7 => 0x76,
        KeyCode::F8 => 0x77,
        KeyCode::F9 => 0x78,
        KeyCode::F10 => 0x79,
        KeyCode::F11 => 0x7A,
        KeyCode::F12 => 0x7B,
        KeyCode::Space => 0x20,
        KeyCode::PrintScreen => 0x2C,
        KeyCode::Insert => 0x2D,
        KeyCode::Delete => 0x2E,
        KeyCode::Home => 0x24,
        KeyCode::End => 0x23,
        KeyCode::PageUp => 0x21,
        KeyCode::PageDown => 0x22,
        KeyCode::ArrowLeft => 0x25,
        KeyCode::ArrowUp => 0x26,
        KeyCode::ArrowRight => 0x27,
        KeyCode::ArrowDown => 0x28,
        KeyCode::Minus => 0xBD,
        KeyCode::Equal => 0xBB,
        KeyCode::BracketLeft => 0xDB,
        KeyCode::BracketRight => 0xDD,
        KeyCode::Backslash => 0xDC,
        KeyCode::Semicolon => 0xBA,
        KeyCode::Quote => 0xDE,
        KeyCode::Backquote => 0xC0,
        KeyCode::Comma => 0xBC,
        KeyCode::Period => 0xBE,
        KeyCode::Slash => 0xBF,
        _ => return None,
    })
}

const WM_APP_RELOAD_HOTKEY: u32 = WM_APP + 51;
const STANDALONE_HOTKEY_ID: i32 = 0x434C; // "CL"

struct WinStandaloneState {
    spec: Mutex<Option<HotkeySpec>>,
    suspended: AtomicBool,
    thread_id: AtomicU32,
}

pub(crate) struct WinStandaloneHotkey {
    state: Arc<WinStandaloneState>,
}

impl WinStandaloneHotkey {
    pub fn start(spec: Option<HotkeySpec>, on_trigger: Arc<dyn Fn() + Send + Sync>) -> Self {
        let state = Arc::new(WinStandaloneState {
            spec: Mutex::new(spec),
            suspended: AtomicBool::new(false),
            thread_id: AtomicU32::new(0),
        });
        let th_state = Arc::clone(&state);
        let _ = thread::Builder::new()
            .name("crosslink-win-hotkey".into())
            .spawn(move || unsafe {
                let tid = GetCurrentThreadId();
                th_state.thread_id.store(tid, Ordering::Release);

                // Force thread message queue creation before registering hotkey
                let mut msg: windows_sys::Win32::UI::WindowsAndMessaging::MSG = std::mem::zeroed();
                let mut registered = false;

                let apply = |registered: &mut bool| {
                    if *registered {
                        let _ = UnregisterHotKey(null_mut(), STANDALONE_HOTKEY_ID);
                        *registered = false;
                    }
                    if th_state.suspended.load(Ordering::Acquire) {
                        return;
                    }
                    let cur = *th_state.spec.lock();
                    if let Some(s) = cur {
                        if let Some(vk) = keycode_to_win_hotkey_vk(s.key) {
                            let mut mods: u32 = MOD_NOREPEAT;
                            if s.alt {
                                mods |= MOD_ALT;
                            }
                            if s.ctrl {
                                mods |= MOD_CONTROL;
                            }
                            if s.shift {
                                mods |= MOD_SHIFT;
                            }
                            if s.meta {
                                mods |= MOD_WIN;
                            }
                            if RegisterHotKey(null_mut(), STANDALONE_HOTKEY_ID, mods, vk) != 0 {
                                *registered = true;
                                tracing::info!(target: "crosslink_audit", event = "hotkey.registered");
                            } else {
                                tracing::warn!(target: "crosslink_audit", event = "hotkey.unavailable");
                                debug!("Standalone RegisterHotKey busy/unavailable for {:?}", s);
                            }
                        }
                    }
                };

                apply(&mut registered);

                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    if msg.message == WM_HOTKEY && msg.wParam as i32 == STANDALONE_HOTKEY_ID {
                        if !th_state.suspended.load(Ordering::Acquire) {
                            on_trigger();
                        }
                    } else if msg.message == WM_APP_RELOAD_HOTKEY {
                        apply(&mut registered);
                    }
                }

                if registered {
                    let _ = UnregisterHotKey(null_mut(), STANDALONE_HOTKEY_ID);
                }
            });

        Self { state }
    }

    pub fn set_hotkey(&self, spec: Option<HotkeySpec>) {
        *self.state.spec.lock() = spec;
        let tid = self.state.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                PostThreadMessageW(tid, WM_APP_RELOAD_HOTKEY, 0, 0);
            }
        }
    }

    pub fn set_suspended(&self, suspended: bool) {
        self.state.suspended.store(suspended, Ordering::Release);
        let tid = self.state.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                PostThreadMessageW(tid, WM_APP_RELOAD_HOTKEY, 0, 0);
            }
        }
    }
}

impl Drop for WinStandaloneHotkey {
    fn drop(&mut self) {
        let tid = self.state.thread_id.swap(0, Ordering::AcqRel);
        if tid != 0 {
            unsafe {
                PostThreadMessageW(tid, WM_QUIT, 0, 0);
            }
        }
    }
}

// =========================================================================
// Client-Mode Cross-Screen File Drag Watcher (OLE IDropTarget Edge Strip)
// =========================================================================

const WM_APP_CLIENT_PROBE: u32 = WM_APP + 21;
const CLIENT_POLL_TIMER_ID: usize = 0xC11E;

struct ClientCatcherState {
    edges_mask: AtomicU8,
    suppressed: AtomicBool,
    hold_suppressed: AtomicBool,
    drag_armed: AtomicBool,
    catcher_visible: AtomicBool,
    catcher_edge: AtomicU8,
    catcher_last_x: AtomicI32,
    catcher_last_y: AtomicI32,
    last_trigger_ms: AtomicU64,
    vx: AtomicI32,
    vy: AtomicI32,
    vw: AtomicI32,
    vh: AtomicI32,
    hwnd: AtomicIsize,
    thread_id: AtomicU32,
    was_down: AtomicBool,
    last_bounds_ms: AtomicU64,
    on_event: Mutex<Option<Arc<dyn Fn(ClientDragEvent) + Send + Sync>>>,
}

static CLIENT_CATCHER_STATE: OnceLock<ClientCatcherState> = OnceLock::new();

fn client_catcher_state() -> &'static ClientCatcherState {
    CLIENT_CATCHER_STATE.get_or_init(|| ClientCatcherState {
        edges_mask: AtomicU8::new(0),
        suppressed: AtomicBool::new(false),
        hold_suppressed: AtomicBool::new(false),
        drag_armed: AtomicBool::new(false),
        catcher_visible: AtomicBool::new(false),
        catcher_edge: AtomicU8::new(0),
        catcher_last_x: AtomicI32::new(i32::MIN),
        catcher_last_y: AtomicI32::new(i32::MIN),
        last_trigger_ms: AtomicU64::new(0),
        vx: AtomicI32::new(0),
        vy: AtomicI32::new(0),
        vw: AtomicI32::new(1920),
        vh: AtomicI32::new(1080),
        hwnd: AtomicIsize::new(0),
        thread_id: AtomicU32::new(0),
        was_down: AtomicBool::new(false),
        last_bounds_ms: AtomicU64::new(0),
        on_event: Mutex::new(None),
    })
}

fn refresh_client_catcher_bounds(st: &ClientCatcherState) {
    let s = get_screen_info();
    st.vx.store(s.virtual_x, Ordering::Relaxed);
    st.vy.store(s.virtual_y, Ordering::Relaxed);
    st.vw.store(s.virtual_width.max(1), Ordering::Relaxed);
    st.vh.store(s.virtual_height.max(1), Ordering::Relaxed);
    st.last_bounds_ms.store(now_ms(), Ordering::Relaxed);
}

fn detect_client_near_edge(st: &ClientCatcherState, x: i32, y: i32, margin: i32) -> Option<u8> {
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
        return Some(0);
    }
    if (mask & EDGE_BIT_RIGHT) != 0 && x >= max_x - margin {
        return Some(1);
    }
    if (mask & EDGE_BIT_TOP) != 0 && y <= vy + margin {
        return Some(2);
    }
    if (mask & EDGE_BIT_BOTTOM) != 0 && y >= max_y - margin {
        return Some(3);
    }
    None
}

fn client_edge_and_norm(st: &ClientCatcherState, edge_idx: u8, px: i32, py: i32) -> (Edge, f32) {
    let vx = st.vx.load(Ordering::Relaxed);
    let vy = st.vy.load(Ordering::Relaxed);
    let vw = st.vw.load(Ordering::Relaxed).max(1);
    let vh = st.vh.load(Ordering::Relaxed).max(1);
    match edge_idx {
        0 => (Edge::Left, ((py - vy) as f32 / vh as f32).clamp(0.02, 0.98)),
        1 => (Edge::Right, ((py - vy) as f32 / vh as f32).clamp(0.02, 0.98)),
        2 => (Edge::Top, ((px - vx) as f32 / vw as f32).clamp(0.02, 0.98)),
        _ => (Edge::Bottom, ((px - vx) as f32 / vw as f32).clamp(0.02, 0.98)),
    }
}

#[repr(C)]
struct ClientEdgeDropTarget {
    vtbl: *const IDropTargetVtbl,
    ref_count: AtomicU32,
    hwnd: HWND,
}

static CLIENT_DROP_TARGET_VTBL: IDropTargetVtbl = IDropTargetVtbl {
    query_interface: client_dt_query_interface,
    add_ref: client_dt_add_ref,
    release: client_dt_release,
    drag_enter: client_dt_drag_enter,
    drag_over: dt_drag_over,
    drag_leave: dt_drag_leave,
    drop: dt_drop,
};

unsafe extern "system" fn client_dt_query_interface(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || riid.is_null() {
        return E_NOINTERFACE;
    }
    let iid = &*riid;
    if guid_eq(iid, &IID_IUNKNOWN) || guid_eq(iid, &IID_IDROPTARGET) {
        *ppv = this;
        client_dt_add_ref(this);
        S_OK
    } else {
        *ppv = null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn client_dt_add_ref(this: *mut c_void) -> u32 {
    let obj = &*(this as *const ClientEdgeDropTarget);
    obj.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn client_dt_release(this: *mut c_void) -> u32 {
    let obj = &*(this as *const ClientEdgeDropTarget);
    let prev = obj.ref_count.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        drop(Box::from_raw(this as *mut ClientEdgeDropTarget));
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn client_dt_drag_enter(
    this: *mut c_void,
    p_data_obj: *mut c_void,
    _grf_key_state: u32,
    pt: u64,
    pdw_effect: *mut u32,
) -> HRESULT {
    if !pdw_effect.is_null() {
        *pdw_effect = DROPEFFECT_NONE;
    }
    let obj = &*(this as *const ClientEdgeDropTarget);
    let st = client_catcher_state();

    st.catcher_visible.store(false, Ordering::Release);
    ShowWindow(obj.hwnd, SW_HIDE);

    let paths = extract_hdrop_paths(p_data_obj);
    if paths.is_empty() {
        st.hold_suppressed.store(true, Ordering::Release);
        return S_OK;
    }

    let now = now_ms();
    let prev = st.last_trigger_ms.swap(now, Ordering::AcqRel);
    if now.saturating_sub(prev) < 350 {
        return S_OK;
    }

    let px = (pt & 0xFFFF_FFFF) as i32;
    let py = ((pt >> 32) & 0xFFFF_FFFF) as i32;
    let edge_idx = st.catcher_edge.load(Ordering::Relaxed);
    let (edge, normalized_pos) = client_edge_and_norm(st, edge_idx, px, py);

    debug!(
        "Windows Client caught cross-screen file drag on {:?} ({} item(s))",
        edge,
        paths.len()
    );

    st.drag_armed.store(true, Ordering::Release);
    send_synthetic_escape();
    if let Some(cb) = st.on_event.lock().clone() {
        cb(ClientDragEvent::EdgeFileDragStart {
            edge,
            normalized_pos,
            paths,
        });
    }
    S_OK
}

unsafe fn position_client_catcher(
    hwnd: HWND,
    st: &ClientCatcherState,
    edge_idx: u8,
    cx: i32,
    cy: i32,
) {
    let vx = st.vx.load(Ordering::Relaxed);
    let vy = st.vy.load(Ordering::Relaxed);
    let vw = st.vw.load(Ordering::Relaxed).max(1);
    let vh = st.vh.load(Ordering::Relaxed).max(1);
    let max_x = vx + vw - 1;
    let max_y = vy + vh - 1;
    let strip_thick = 14;
    let strip_span = 280;
    let (wx, wy, ww, wh) = match edge_idx {
        0 => {
            let h = strip_span.min(vh);
            let y = (cy - h / 2).clamp(vy, vy + vh - h);
            (vx, y, strip_thick, h)
        }
        1 => {
            let h = strip_span.min(vh);
            let y = (cy - h / 2).clamp(vy, vy + vh - h);
            (max_x - strip_thick + 1, y, strip_thick, h)
        }
        2 => {
            let w = strip_span.min(vw);
            let x = (cx - w / 2).clamp(vx, vx + vw - w);
            (x, vy, w, strip_thick)
        }
        _ => {
            let w = strip_span.min(vw);
            let x = (cx - w / 2).clamp(vx, vx + vw - w);
            (x, max_y - strip_thick + 1, w, strip_thick)
        }
    };
    SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        wx,
        wy,
        ww,
        wh,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
    st.catcher_edge.store(edge_idx, Ordering::Relaxed);
    st.catcher_last_x.store(cx, Ordering::Relaxed);
    st.catcher_last_y.store(cy, Ordering::Relaxed);
    st.catcher_visible.store(true, Ordering::Release);
}

unsafe extern "system" fn client_catcher_wnd_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER if w_param == CLIENT_POLL_TIMER_ID => {
            let st = client_catcher_state();
            if st.edges_mask.load(Ordering::Relaxed) == 0 {
                if st.catcher_visible.swap(false, Ordering::AcqRel) {
                    ShowWindow(hwnd, SW_HIDE);
                }
                return 0;
            }
            if now_ms().saturating_sub(st.last_bounds_ms.load(Ordering::Relaxed)) >= 4000 {
                refresh_client_catcher_bounds(st);
            }
            let down = is_left_button_down();
            let prev_down = st.was_down.swap(down, Ordering::AcqRel);
            if !down {
                if st.catcher_visible.swap(false, Ordering::AcqRel) {
                    ShowWindow(hwnd, SW_HIDE);
                }
                st.hold_suppressed.store(false, Ordering::Release);
                if prev_down && st.drag_armed.swap(false, Ordering::AcqRel) {
                    if let Some(cb) = st.on_event.lock().clone() {
                        cb(ClientDragEvent::LocalLeftButtonUp);
                    }
                }
                return 0;
            }
            if st.suppressed.load(Ordering::Acquire) || st.hold_suppressed.load(Ordering::Acquire) {
                if st.catcher_visible.swap(false, Ordering::AcqRel) {
                    ShowWindow(hwnd, SW_HIDE);
                }
                return 0;
            }
            let mut pt = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut pt) != 0 {
                if let Some(edge_idx) = detect_client_near_edge(st, pt.x, pt.y, 20) {
                    let already_vis = st.catcher_visible.load(Ordering::Acquire);
                    let lx = st.catcher_last_x.load(Ordering::Relaxed);
                    let ly = st.catcher_last_y.load(Ordering::Relaxed);
                    if !already_vis || (pt.x - lx).abs() > 48 || (pt.y - ly).abs() > 48 {
                        position_client_catcher(hwnd, st, edge_idx, pt.x, pt.y);
                    }
                } else if st.catcher_visible.load(Ordering::Acquire)
                    && detect_client_near_edge(st, pt.x, pt.y, 38).is_none()
                {
                    st.catcher_visible.store(false, Ordering::Release);
                    ShowWindow(hwnd, SW_HIDE);
                }
            }
            0
        }
        WM_APP_CLIENT_PROBE => {
            let st = client_catcher_state();
            if st.suppressed.load(Ordering::Acquire)
                || st.hold_suppressed.load(Ordering::Acquire)
                || !is_left_button_down()
            {
                return 0;
            }
            let edge_idx = (w_param & 0x3) as u8;
            let mut pt = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut pt) != 0 {
                position_client_catcher(hwnd, st, edge_idx, pt.x, pt.y);
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

pub(crate) struct WinClientFileDragWatcher {
    stopped: AtomicBool,
}

impl WinClientFileDragWatcher {
    pub fn start(on_event: Arc<dyn Fn(ClientDragEvent) + Send + Sync>) -> Self {
        let st = client_catcher_state();
        let prev_tid = st.thread_id.swap(0, Ordering::AcqRel);
        if prev_tid != 0 {
            unsafe {
                PostThreadMessageW(prev_tid, WM_QUIT, 0, 0);
            }
        }
        *st.on_event.lock() = Some(on_event);
        st.edges_mask.store(0, Ordering::Relaxed);
        st.suppressed.store(false, Ordering::Release);
        st.hold_suppressed.store(false, Ordering::Release);
        st.drag_armed.store(false, Ordering::Release);
        st.catcher_visible.store(false, Ordering::Release);
        refresh_client_catcher_bounds(st);

        let _ = thread::Builder::new()
            .name("crosslink-win-client-drag".to_string())
            .spawn(move || unsafe {
                let st = client_catcher_state();
                let tid = GetCurrentThreadId();
                st.thread_id.store(tid, Ordering::Release);
                let ole_ok = OleInitialize(null_mut()) >= 0;

                let hmod = GetModuleHandleW(null());
                let class_name: Vec<u16> =
                    "CrossLinkClientEdgeCatcher\0".encode_utf16().collect();
                let wc = WNDCLASSW {
                    style: 0,
                    lpfnWndProc: Some(client_catcher_wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hmod,
                    hIcon: null_mut(),
                    hCursor: null_mut(),
                    hbrBackground: null_mut(),
                    lpszMenuName: null(),
                    lpszClassName: class_name.as_ptr(),
                };
                RegisterClassW(&wc);

                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
                    class_name.as_ptr(),
                    class_name.as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    14,
                    280,
                    null_mut(),
                    null_mut(),
                    hmod,
                    null_mut(),
                );

                let mut target_ptr: *mut ClientEdgeDropTarget = null_mut();
                if !hwnd.is_null() {
                    SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
                    ShowWindow(hwnd, SW_HIDE);
                    st.hwnd.store(hwnd as isize, Ordering::Release);
                    if ole_ok {
                        let target = Box::into_raw(Box::new(ClientEdgeDropTarget {
                            vtbl: &CLIENT_DROP_TARGET_VTBL,
                            ref_count: AtomicU32::new(1),
                            hwnd,
                        }));
                        if RegisterDragDrop(hwnd, target as *mut c_void) >= 0 {
                            target_ptr = target;
                        } else {
                            client_dt_release(target as *mut c_void);
                        }
                    }
                    SetTimer(hwnd, CLIENT_POLL_TIMER_ID, 20, None);
                }

                let mut msg: windows_sys::Win32::UI::WindowsAndMessaging::MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                if !hwnd.is_null() {
                    KillTimer(hwnd, CLIENT_POLL_TIMER_ID);
                    st.hwnd.store(0, Ordering::Release);
                    if !target_ptr.is_null() {
                        RevokeDragDrop(hwnd);
                        client_dt_release(target_ptr as *mut c_void);
                    }
                    DestroyWindow(hwnd);
                }
                if ole_ok {
                    OleUninitialize();
                }
                st.thread_id
                    .compare_exchange(tid, 0, Ordering::AcqRel, Ordering::Relaxed)
                    .ok();
            });

        Self {
            stopped: AtomicBool::new(false),
        }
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
        let st = client_catcher_state();
        st.edges_mask.store(mask, Ordering::Relaxed);
        refresh_client_catcher_bounds(st);
    }

    pub fn set_suppressed(&self, suppressed: bool) {
        client_catcher_state()
            .suppressed
            .store(suppressed, Ordering::Release);
    }

    pub fn probe_edge_now(&self, edge: Edge, _normalized_pos: f32) {
        let st = client_catcher_state();
        let raw = st.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            let idx: usize = match edge {
                Edge::Left => 0,
                Edge::Right => 1,
                Edge::Top => 2,
                Edge::Bottom => 3,
            };
            unsafe {
                PostMessageW(raw as HWND, WM_APP_CLIENT_PROBE, idx, 0);
            }
        }
    }

    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let st = client_catcher_state();
        st.edges_mask.store(0, Ordering::Relaxed);
        *st.on_event.lock() = None;
        let tid = st.thread_id.swap(0, Ordering::AcqRel);
        if tid != 0 {
            unsafe {
                PostThreadMessageW(tid, WM_QUIT, 0, 0);
            }
        }
    }
}

impl Drop for WinClientFileDragWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_live_explorer_window_via_com_if_open() {
        // Probe an actual Explorer window if one exists on the session; test never fails in headless CI.
        let cls: Vec<u16> = "CabinetWClass\0".encode_utf16().collect();
        let hwnd = unsafe { FindWindowExW(null_mut(), null_mut(), cls.as_ptr(), null()) };
        if !hwnd.is_null() {
            if let Some(p) = resolve_explorer_window_dir(hwnd) {
                assert!(p.is_dir());
            }
        }
        // Exercise COM IShellWindows enumeration cleanly even when no CabinetWClass is in this desktop.
        let _ = resolve_explorer_window_dir(null_mut());
    }

    #[test]
    fn fullscreen_classifier_ignores_maximized_frameless_and_shell_windows() {
        let mon = (0, 0, 1920, 1080);
        // Exclusive D3D game -> always fullscreen
        assert!(classify_fullscreen_candidate(
            Some(QUNS_RUNNING_D3D_FULL_SCREEN),
            false,
            WS_POPUP,
            0,
            "GameWnd",
            mon,
            mon
        ));
        // Borderless fullscreen game / Chrome F11 (QUNS_BUSY, WS_POPUP without caption/thickframe/maximize)
        assert!(classify_fullscreen_candidate(
            Some(2), // QUNS_BUSY
            false,
            WS_POPUP,
            0,
            "Chrome_WidgetWin_1",
            mon,
            mon
        ));
        // Normal desktop (QUNS_ACCEPTS_NOTIFICATIONS) -> never fullscreen even if frameless & monitor-sized
        assert!(!classify_fullscreen_candidate(
            Some(QUNS_ACCEPTS_NOTIFICATIONS),
            false,
            WS_POPUP,
            0,
            "DesktopOrganizer",
            mon,
            mon
        ));
        // Maximized custom-chrome frameless app with auto-hide taskbar (WS_MAXIMIZE | WS_THICKFRAME) -> NOT fullscreen
        assert!(!classify_fullscreen_candidate(
            Some(2), // QUNS_BUSY
            false,
            WS_MAXIMIZE | WS_THICKFRAME,
            0,
            "Chrome_WidgetWin_1",
            (-8, -8, 1928, 1088),
            mon
        ));
        // Desktop tool / widget overlay (WS_EX_TOOLWINDOW) -> NOT fullscreen
        assert!(!classify_fullscreen_candidate(
            Some(2),
            false,
            WS_POPUP,
            WS_EX_TOOLWINDOW,
            "WallpaperOverlay",
            mon,
            mon
        ));
        // Minimized / iconic foreground window -> NOT fullscreen
        assert!(!classify_fullscreen_candidate(
            Some(QUNS_RUNNING_D3D_FULL_SCREEN),
            true,
            WS_POPUP,
            0,
            "GameWnd",
            mon,
            mon
        ));
        // Shell / desktop class -> NOT fullscreen
        assert!(!classify_fullscreen_candidate(
            Some(2),
            false,
            WS_POPUP,
            0,
            "Shell_Desktop",
            mon,
            mon
        ));
    }

    #[test]
    fn background_power_throttling_opt_out_and_elevation_probe_do_not_panic() {
        disable_background_power_throttling();
        let _ = is_current_process_elevated();
        let _ = is_foreground_window_elevated_blocked();
    }
}
