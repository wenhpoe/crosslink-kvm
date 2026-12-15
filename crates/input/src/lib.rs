use crosslink_protocol::{
    DropTargetInfo, DropTargetKind, Edge, HandoffKind, InputEvent, KeyCode, MouseButton, OsKind,
    ScreenInfo,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use thiserror::Error;

#[cfg(windows)]
mod windows;

/// Only an actual, unambiguous Windows display may be shared. Never use
/// ScreenInfo::default() or the synthesized monitor from get_screen_info().
#[derive(Clone, PartialEq)]
pub struct DesktopOutput {
    pub id: String,
    pub virtual_display: bool,
    pub monitor: crosslink_protocol::MonitorRect,
}

pub fn desktop_output() -> Option<DesktopOutput> {
    #[cfg(windows)]
    return windows::desktop_output();
    #[cfg(not(windows))]
    None
}

/// Enumerate all active Windows display outputs (1..=4, sorted spatially left-to-right, top-to-bottom)
/// for single-monitor or multi-monitor extended headless mode.
pub fn desktop_outputs() -> Vec<DesktopOutput> {
    #[cfg(windows)]
    return windows::desktop_outputs();
    #[cfg(not(windows))]
    Vec::new()
}
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::prompt_accessibility_permission;
#[cfg(any(target_os = "macos", test))]
mod macos_repair;
#[cfg(target_os = "linux")]
mod linux;

#[derive(Debug, Error)]
pub enum InputError {
    #[error("failed to initialize input hook/capture: {0}")]
    CaptureInit(String),
    #[error("failed to inject input event: {0}")]
    InjectFailed(String),
    #[error("permission required: {0}")]
    PermissionDenied(String),
    #[error("unsupported platform or display server: {0}")]
    Unsupported(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlobalHotkey {
    /// `Ctrl+Alt+V`: toggle cross-machine Unified Clipboard Vault popup.
    OpenClipboardVault,
    /// `Ctrl+Alt+B`: Cross-OS Handoff (beam active browser URL/context to peer).
    HandoffBeam,
    /// `Ctrl+Alt+F`: trigger visual Cursor Sonar pulse on currently focused screen.
    FindCursorSonar,
    /// `Ctrl+Alt+L`: Sync Lock all connected machines.
    SyncLockAll,
    /// Customizable global screenshot hotkey (default `Ctrl+Alt+A`): opens Snip on whichever
    /// machine (Host or Client) currently holds active cursor focus.
    TriggerSnip,
}

/// Customizable keyboard shortcut specification (modifiers + primary key).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeySpec {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    pub key: KeyCode,
}

impl HotkeySpec {
    pub const fn default_snip() -> Self {
        Self {
            ctrl: true,
            alt: true,
            shift: false,
            meta: false,
            key: KeyCode::KeyA,
        }
    }

    /// Pack an optional `HotkeySpec` into a lock-free `u32` for zero-overhead OS hook matching.
    /// Layout: bit 0 = enabled, bits 1..4 = ctrl/alt/shift/meta, bits 8..23 = evdev key id.
    pub fn pack(spec: Option<Self>) -> u32 {
        let Some(s) = spec else {
            return 0;
        };
        let Some(evdev) = s.key.to_linux_evdev() else {
            return 0;
        };
        let mut bits: u32 = 1;
        if s.ctrl {
            bits |= 1 << 1;
        }
        if s.alt {
            bits |= 1 << 2;
        }
        if s.shift {
            bits |= 1 << 3;
        }
        if s.meta {
            bits |= 1 << 4;
        }
        bits | ((evdev as u32) << 8)
    }

    /// Lock-free hotkey check suitable for Win32 `WH_KEYBOARD_LL` and macOS `CGEventTap`.
    #[inline]
    pub fn matches_packed(
        packed: u32,
        ctrl: bool,
        alt: bool,
        shift: bool,
        meta: bool,
        key: KeyCode,
    ) -> bool {
        if (packed & 1) == 0 {
            return false;
        }
        let Some(evdev) = key.to_linux_evdev() else {
            return false;
        };
        let expected_evdev = ((packed >> 8) & 0xFFFF) as u16;
        if evdev != expected_evdev {
            return false;
        }
        let need_ctrl = (packed & (1 << 1)) != 0;
        let need_alt = (packed & (1 << 2)) != 0;
        let need_shift = (packed & (1 << 3)) != 0;
        let need_meta = (packed & (1 << 4)) != 0;
        ctrl == need_ctrl && alt == need_alt && shift == need_shift && meta == need_meta
    }
}

/// Parse a user-friendly shortcut string such as `"Ctrl+Alt+A"`, `"Cmd+Shift+4"`, or `"F1"`.
/// Returns `None` if empty, `"none"`, `"disabled"`, or invalid.
pub fn parse_hotkey_string(raw: &str) -> Option<HotkeySpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("disabled")
        || trimmed.eq_ignore_ascii_case("off")
    {
        return None;
    }

    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut meta = false;
    let mut key: Option<KeyCode> = None;

    for part in trimmed.split('+').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let lower = part.to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" | "ctl" => ctrl = true,
            "alt" | "option" | "opt" => alt = true,
            "shift" => shift = true,
            "meta" | "cmd" | "command" | "win" | "super" | "⌘" => meta = true,
            other => {
                let parsed = parse_key_token(other)?;
                key = Some(parsed);
            }
        }
    }

    let key = key?;
    let is_standalone_fn = matches!(
        key,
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
            | KeyCode::PrintScreen
    );
    // Reject bare typing keys (e.g. "A") without a modifier so normal typing is never blocked.
    if !ctrl && !alt && !shift && !meta && !is_standalone_fn {
        return None;
    }

    Some(HotkeySpec {
        ctrl,
        alt,
        shift,
        meta,
        key,
    })
}

fn parse_key_token(tok: &str) -> Option<KeyCode> {
    let t = tok.trim().to_ascii_lowercase();
    if t.len() == 1 {
        let b = t.as_bytes()[0];
        return match b {
            b'a' => Some(KeyCode::KeyA),
            b'b' => Some(KeyCode::KeyB),
            b'c' => Some(KeyCode::KeyC),
            b'd' => Some(KeyCode::KeyD),
            b'e' => Some(KeyCode::KeyE),
            b'f' => Some(KeyCode::KeyF),
            b'g' => Some(KeyCode::KeyG),
            b'h' => Some(KeyCode::KeyH),
            b'i' => Some(KeyCode::KeyI),
            b'j' => Some(KeyCode::KeyJ),
            b'k' => Some(KeyCode::KeyK),
            b'l' => Some(KeyCode::KeyL),
            b'm' => Some(KeyCode::KeyM),
            b'n' => Some(KeyCode::KeyN),
            b'o' => Some(KeyCode::KeyO),
            b'p' => Some(KeyCode::KeyP),
            b'q' => Some(KeyCode::KeyQ),
            b'r' => Some(KeyCode::KeyR),
            b's' => Some(KeyCode::KeyS),
            b't' => Some(KeyCode::KeyT),
            b'u' => Some(KeyCode::KeyU),
            b'v' => Some(KeyCode::KeyV),
            b'w' => Some(KeyCode::KeyW),
            b'x' => Some(KeyCode::KeyX),
            b'y' => Some(KeyCode::KeyY),
            b'z' => Some(KeyCode::KeyZ),
            b'0' => Some(KeyCode::Digit0),
            b'1' => Some(KeyCode::Digit1),
            b'2' => Some(KeyCode::Digit2),
            b'3' => Some(KeyCode::Digit3),
            b'4' => Some(KeyCode::Digit4),
            b'5' => Some(KeyCode::Digit5),
            b'6' => Some(KeyCode::Digit6),
            b'7' => Some(KeyCode::Digit7),
            b'8' => Some(KeyCode::Digit8),
            b'9' => Some(KeyCode::Digit9),
            b'-' => Some(KeyCode::Minus),
            b'=' => Some(KeyCode::Equal),
            b'[' => Some(KeyCode::BracketLeft),
            b']' => Some(KeyCode::BracketRight),
            b'\\' => Some(KeyCode::Backslash),
            b';' => Some(KeyCode::Semicolon),
            b'\'' => Some(KeyCode::Quote),
            b'`' => Some(KeyCode::Backquote),
            b',' => Some(KeyCode::Comma),
            b'.' => Some(KeyCode::Period),
            b'/' => Some(KeyCode::Slash),
            _ => None,
        };
    }
    match t.as_str() {
        "f1" => Some(KeyCode::F1),
        "f2" => Some(KeyCode::F2),
        "f3" => Some(KeyCode::F3),
        "f4" => Some(KeyCode::F4),
        "f5" => Some(KeyCode::F5),
        "f6" => Some(KeyCode::F6),
        "f7" => Some(KeyCode::F7),
        "f8" => Some(KeyCode::F8),
        "f9" => Some(KeyCode::F9),
        "f10" => Some(KeyCode::F10),
        "f11" => Some(KeyCode::F11),
        "f12" => Some(KeyCode::F12),
        "space" => Some(KeyCode::Space),
        "printscreen" | "prtsc" | "prtscr" => Some(KeyCode::PrintScreen),
        "insert" | "ins" => Some(KeyCode::Insert),
        "delete" | "del" => Some(KeyCode::Delete),
        "home" => Some(KeyCode::Home),
        "end" => Some(KeyCode::End),
        "pageup" | "pgup" => Some(KeyCode::PageUp),
        "pagedown" | "pgdn" => Some(KeyCode::PageDown),
        "up" | "arrowup" => Some(KeyCode::ArrowUp),
        "down" | "arrowdown" => Some(KeyCode::ArrowDown),
        "left" | "arrowleft" => Some(KeyCode::ArrowLeft),
        "right" | "arrowright" => Some(KeyCode::ArrowRight),
        "minus" => Some(KeyCode::Minus),
        "equal" => Some(KeyCode::Equal),
        "bracketleft" => Some(KeyCode::BracketLeft),
        "bracketright" => Some(KeyCode::BracketRight),
        "backslash" => Some(KeyCode::Backslash),
        "semicolon" => Some(KeyCode::Semicolon),
        "quote" => Some(KeyCode::Quote),
        "backquote" => Some(KeyCode::Backquote),
        "comma" => Some(KeyCode::Comma),
        "period" => Some(KeyCode::Period),
        "slash" => Some(KeyCode::Slash),
        other => {
            if let Some(rest) = other.strip_prefix("key") {
                if rest.len() == 1 {
                    return parse_key_token(rest);
                }
            }
            if let Some(rest) = other.strip_prefix("digit") {
                if rest.len() == 1 {
                    return parse_key_token(rest);
                }
            }
            None
        }
    }
}

/// Format a `HotkeySpec` into its canonical display/config string (e.g. `"Ctrl+Alt+A"`).
pub fn format_hotkey_spec(spec: &HotkeySpec) -> String {
    let mut parts: Vec<&'static str> = Vec::with_capacity(5);
    if spec.ctrl {
        parts.push("Ctrl");
    }
    if spec.alt {
        parts.push("Alt");
    }
    if spec.shift {
        parts.push("Shift");
    }
    if spec.meta {
        parts.push("Meta");
    }
    let key_name = match spec.key {
        KeyCode::KeyA => "A",
        KeyCode::KeyB => "B",
        KeyCode::KeyC => "C",
        KeyCode::KeyD => "D",
        KeyCode::KeyE => "E",
        KeyCode::KeyF => "F",
        KeyCode::KeyG => "G",
        KeyCode::KeyH => "H",
        KeyCode::KeyI => "I",
        KeyCode::KeyJ => "J",
        KeyCode::KeyK => "K",
        KeyCode::KeyL => "L",
        KeyCode::KeyM => "M",
        KeyCode::KeyN => "N",
        KeyCode::KeyO => "O",
        KeyCode::KeyP => "P",
        KeyCode::KeyQ => "Q",
        KeyCode::KeyR => "R",
        KeyCode::KeyS => "S",
        KeyCode::KeyT => "T",
        KeyCode::KeyU => "U",
        KeyCode::KeyV => "V",
        KeyCode::KeyW => "W",
        KeyCode::KeyX => "X",
        KeyCode::KeyY => "Y",
        KeyCode::KeyZ => "Z",
        KeyCode::Digit0 => "0",
        KeyCode::Digit1 => "1",
        KeyCode::Digit2 => "2",
        KeyCode::Digit3 => "3",
        KeyCode::Digit4 => "4",
        KeyCode::Digit5 => "5",
        KeyCode::Digit6 => "6",
        KeyCode::Digit7 => "7",
        KeyCode::Digit8 => "8",
        KeyCode::Digit9 => "9",
        KeyCode::F1 => "F1",
        KeyCode::F2 => "F2",
        KeyCode::F3 => "F3",
        KeyCode::F4 => "F4",
        KeyCode::F5 => "F5",
        KeyCode::F6 => "F6",
        KeyCode::F7 => "F7",
        KeyCode::F8 => "F8",
        KeyCode::F9 => "F9",
        KeyCode::F10 => "F10",
        KeyCode::F11 => "F11",
        KeyCode::F12 => "F12",
        KeyCode::Space => "Space",
        KeyCode::PrintScreen => "PrintScreen",
        KeyCode::Insert => "Insert",
        KeyCode::Delete => "Delete",
        KeyCode::Home => "Home",
        KeyCode::End => "End",
        KeyCode::PageUp => "PageUp",
        KeyCode::PageDown => "PageDown",
        KeyCode::ArrowUp => "Up",
        KeyCode::ArrowDown => "Down",
        KeyCode::ArrowLeft => "Left",
        KeyCode::ArrowRight => "Right",
        KeyCode::Minus => "-",
        KeyCode::Equal => "=",
        KeyCode::BracketLeft => "[",
        KeyCode::BracketRight => "]",
        KeyCode::Backslash => "\\",
        KeyCode::Semicolon => ";",
        KeyCode::Quote => "'",
        KeyCode::Backquote => "`",
        KeyCode::Comma => ",",
        KeyCode::Period => ".",
        KeyCode::Slash => "/",
        _ => "A",
    };
    parts.push(key_name);
    parts.join("+")
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModifierState {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

#[derive(Debug, Clone)]
pub enum CapturedEvent {
    /// Emitted in local monitoring mode so the engine can detect screen edges.
    LocalMouseMove { x: i32, y: i32 },
    /// Emitted in Windows headless native-cursor mode when the OS hardware cursor moves
    /// directly across the fullscreen remote desktop window (0ms hardware cursor latency).
    HeadlessNativeMove {
        /// Clamped physical desktop X coordinate inside the remote content rect.
        x: i32,
        /// Clamped physical desktop Y coordinate inside the remote content rect.
        y: i32,
        /// Accumulated push beyond the clipped content boundary (`<0` left, `>0` right).
        push_x: i32,
        /// Accumulated push beyond the clipped content boundary (`<0` top, `>0` bottom).
        push_y: i32,
    },
    /// Emitted in remote captured mode to forward directly over the network.
    RemoteInput(InputEvent),
    /// User dragged OS files to a connected screen edge while holding left mouse button.
    EdgeFileDragStart {
        edge: Edge,
        normalized_pos: f32,
        paths: Vec<PathBuf>,
    },
    /// User released the physical left mouse button on a remote screen during cross-screen drag.
    EdgeFileDragDrop,
    /// Global productivity hotkey triggered inside the native OS hook.
    HotkeyTriggered(GlobalHotkey),
    /// Emergency fail-safe hotkey (`Ctrl + Alt + Esc`) triggered inside the OS hook.
    EmergencyRelease,
    /// OS display geometry or resolution changed (e.g. monitor wake/hotplug/DPI change).
    ScreenChanged,
    /// Windows UIPI blocked low-level mouse hooks because an Administrator window is foreground
    /// while CrossLink is running without elevation.
    ElevatedForegroundBlocked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformDiagnostics {
    pub os: OsKind,
    pub display_server: String,
    pub capture_ready: bool,
    pub inject_ready: bool,
    #[serde(default)]
    pub is_elevated: bool,
    pub warnings: Vec<String>,
}

/// Control handle for a running native input capture thread.
pub trait InputCaptureHandle: Send + Sync {
    fn left_button_down(&self) -> bool {
        is_left_button_down()
    }

    /// Switch into remote capture mode: suppresses local input delivery and emits
    /// relative mouse deltas + keyboard/button events anchored at `(anchor_x, anchor_y)`.
    fn enter_remote_mode(&self, anchor_x: i32, anchor_y: i32);

    /// Switch into native-hardware-cursor headless mode (Windows Host):
    /// keeps the local OS hardware cursor visible & moving at 0ms latency inside `clip_rect`
    /// `(left, top, right, bottom)` while swallowing clicks, wheels, and keyboard globally.
    /// Returns `true` when activated; `false` instructs the engine to fall back to `enter_remote_mode`.
    fn enter_headless_native_cursor(
        &self,
        _entry_x: i32,
        _entry_y: i32,
        _clip_rect: (i32, i32, i32, i32),
    ) -> bool {
        false
    }

    /// Extended native-hardware-cursor entry supporting multi-monitor headless desktops where
    /// `apply_clip = false` lets Windows natively bound the cursor across non-rectangular/L-shaped
    /// monitor layouts while still measuring outward boundary push against `outer_bounds`.
    fn enter_headless_native_cursor_ex(
        &self,
        entry_x: i32,
        entry_y: i32,
        outer_bounds: (i32, i32, i32, i32),
        _apply_clip: bool,
    ) -> bool {
        self.enter_headless_native_cursor(entry_x, entry_y, outer_bounds)
    }

    /// Update the hardware cursor clip rectangle while native-cursor headless mode is active.
    fn update_headless_clip_rect(&self, _clip_rect: (i32, i32, i32, i32)) {}

    fn update_headless_clip_rect_ex(&self, outer_bounds: (i32, i32, i32, i32), _apply_clip: bool) {
        self.update_headless_clip_rect(outer_bounds);
    }

    /// Return control to the local desktop and warp cursor to `(return_x, return_y)`.
    fn exit_remote_mode(&self, return_x: i32, return_y: i32);

    /// Check whether local input is currently suppressed for a remote target.
    fn is_remote_captured(&self) -> bool;

    /// Inform the native capture backend which screen edges currently have a connected neighbor:
    /// `[left, right, top, bottom]`. Used to arm cross-screen file-drag detection only on active edges.
    fn set_connected_edges(&self, _edges: [bool; 4]) {}

    /// Inform the native capture backend whether a cross-screen file drag session is active.
    /// While active, releasing the physical left mouse button emits `EdgeFileDragDrop`.
    fn set_remote_file_dragging(&self, _active: bool) {}

    /// Read the currently held modifier keys (used for Edge Modifier Gate).
    fn active_modifiers(&self) -> ModifierState {
        ModifierState::default()
    }

    /// Update the live customizable global screenshot hotkey (takes effect immediately without restart).
    fn set_snip_hotkey(&self, _spec: Option<HotkeySpec>) {}

    /// Stop hooks cleanly and terminate the native capture thread.
    fn stop(&self);
}

/// Lightweight global screenshot hotkey watcher active in Standby & Client modes
/// (automatically suspended while Host `InputCaptureHandle` owns the low-level keyboard hook).
pub struct StandaloneHotkeyWatcher {
    #[cfg(windows)]
    inner: windows::WinStandaloneHotkey,
    #[cfg(target_os = "macos")]
    inner: macos::MacStandaloneHotkey,
}

impl StandaloneHotkeyWatcher {
    pub fn start<F>(spec: Option<HotkeySpec>, on_trigger: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        #[cfg(windows)]
        {
            Self {
                inner: windows::WinStandaloneHotkey::start(spec, std::sync::Arc::new(on_trigger)),
            }
        }
        #[cfg(target_os = "macos")]
        {
            Self {
                inner: macos::MacStandaloneHotkey::start(spec, std::sync::Arc::new(on_trigger)),
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (spec, on_trigger);
            Self {}
        }
    }

    pub fn set_hotkey(&self, spec: Option<HotkeySpec>) {
        #[cfg(any(windows, target_os = "macos"))]
        {
            self.inner.set_hotkey(spec);
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = spec;
        }
    }

    pub fn set_suspended(&self, suspended: bool) {
        #[cfg(any(windows, target_os = "macos"))]
        {
            self.inner.set_suspended(suspended);
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = suspended;
        }
    }
}

/// Events emitted by `ClientFileDragWatcher` when a user drags OS files to a connected screen edge
/// on a Client machine (using either Host's shared mouse or Client's own physical mouse/trackpad).
#[derive(Debug, Clone)]
pub enum ClientDragEvent {
    EdgeFileDragStart {
        edge: Edge,
        normalized_pos: f32,
        paths: Vec<PathBuf>,
    },
    LocalLeftButtonUp,
}

/// Lightweight cross-screen file-drag watcher active while a machine is running in Client mode,
/// enabling symmetric Client -> Host (and Client -> Client) file dragging without requiring a full
/// Host keyboard/mouse capture hook.
pub struct ClientFileDragWatcher {
    #[cfg(windows)]
    inner: windows::WinClientFileDragWatcher,
    #[cfg(target_os = "macos")]
    inner: macos::MacClientFileDragWatcher,
}

impl ClientFileDragWatcher {
    pub fn start<F>(on_event: F) -> Self
    where
        F: Fn(ClientDragEvent) + Send + Sync + 'static,
    {
        #[cfg(windows)]
        {
            Self {
                inner: windows::WinClientFileDragWatcher::start(std::sync::Arc::new(on_event)),
            }
        }
        #[cfg(target_os = "macos")]
        {
            Self {
                inner: macos::MacClientFileDragWatcher::start(std::sync::Arc::new(on_event)),
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = on_event;
            Self {}
        }
    }

    pub fn set_connected_edges(&self, edges: [bool; 4]) {
        #[cfg(any(windows, target_os = "macos"))]
        {
            self.inner.set_connected_edges(edges);
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = edges;
        }
    }

    /// Suppress the OS edge file catcher while a local floating Pin window is being dragged.
    pub fn set_suppressed(&self, suppressed: bool) {
        #[cfg(any(windows, target_os = "macos"))]
        {
            self.inner.set_suppressed(suppressed);
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = suppressed;
        }
    }

    /// Proactively probe a connected edge right when Host's mouse pushes there with LButton held.
    pub fn probe_edge_now(&self, edge: Edge, normalized_pos: f32) {
        #[cfg(any(windows, target_os = "macos"))]
        {
            self.inner.probe_edge_now(edge, normalized_pos);
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (edge, normalized_pos);
        }
    }

    pub fn stop(&self) {
        #[cfg(any(windows, target_os = "macos"))]
        {
            self.inner.stop();
        }
    }
}

/// Cross-platform synthetic input injector used on Client machines.
pub trait InputInjector: Send + Sync {
    fn inject(&self, event: InputEvent, swap_ctrl_meta: bool) -> Result<(), InputError>;
    fn warp_to_edge(&self, edge: Edge, normalized_pos: f32) -> Result<(i32, i32), InputError>;
    fn warp_to(&self, x: i32, y: i32) -> Result<(), InputError>;
    fn release_all(&self) -> Result<(), InputError>;
    fn screen_info(&self) -> ScreenInfo;
}

/// Helper for mapping an incoming `(edge, normalized_pos)` into virtual desktop coordinates.
pub fn edge_entry_coords(screen: &ScreenInfo, edge: Edge, normalized_pos: f32) -> (i32, i32) {
    let t = normalized_pos.clamp(0.02, 0.98);
    let min_x = screen.virtual_x;
    let min_y = screen.virtual_y;
    let max_x = screen.virtual_x + (screen.virtual_width - 1).max(1);
    let max_y = screen.virtual_y + (screen.virtual_height - 1).max(1);

    match edge {
        Edge::Left => (
            min_x + 2,
            min_y + ((screen.virtual_height as f32) * t) as i32,
        ),
        Edge::Right => (
            max_x - 2,
            min_y + ((screen.virtual_height as f32) * t) as i32,
        ),
        Edge::Top => (
            min_x + ((screen.virtual_width as f32) * t) as i32,
            min_y + 2,
        ),
        Edge::Bottom => (
            min_x + ((screen.virtual_width as f32) * t) as i32,
            max_y - 2,
        ),
    }
}

/// Query local virtual desktop geometry and monitors.
pub fn get_screen_info() -> ScreenInfo {
    #[cfg(windows)]
    {
        windows::get_screen_info()
    }
    #[cfg(target_os = "macos")]
    {
        macos::get_screen_info()
    }
    #[cfg(target_os = "linux")]
    {
        linux::get_screen_info()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        ScreenInfo::default()
    }
}

/// Check OS-specific permissions and display server readiness.
pub fn check_platform_diagnostics() -> PlatformDiagnostics {
    #[cfg(windows)]
    {
        windows::check_diagnostics()
    }
    #[cfg(target_os = "macos")]
    {
        macos::check_diagnostics()
    }
    #[cfg(target_os = "linux")]
    {
        linux::check_diagnostics()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        PlatformDiagnostics {
            os: OsKind::Unknown,
            display_server: "Unknown".into(),
            capture_ready: false,
            inject_ready: false,
            is_elevated: false,
            warnings: vec!["Unsupported OS".into()],
        }
    }
}

/// Start native global input capture on a dedicated OS thread.
pub fn start_capture() -> Result<(Box<dyn InputCaptureHandle>, Receiver<CapturedEvent>), InputError> {
    #[cfg(windows)]
    {
        windows::start_capture()
    }
    #[cfg(target_os = "macos")]
    {
        macos::start_capture()
    }
    #[cfg(target_os = "linux")]
    {
        linux::start_capture()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err(InputError::Unsupported("Unsupported OS".into()))
    }
}

/// Create the native input injector for the current OS.
pub fn create_injector() -> Result<Box<dyn InputInjector>, InputError> {
    #[cfg(windows)]
    {
        windows::create_injector()
    }
    #[cfg(target_os = "macos")]
    {
        macos::create_injector()
    }
    #[cfg(target_os = "linux")]
    {
        linux::create_injector()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err(InputError::Unsupported("Unsupported OS".into()))
    }
}

/// Probe the exact drop target currently underneath the local mouse cursor:
/// - Desktop wallpaper/icons -> `DropTargetKind::Desktop` with `~/Desktop` path
/// - Open File Manager window (macOS Finder, Windows File Explorer, Linux FM) ->
///   `DropTargetKind::Directory` with the resolved folder path
/// - Any other application window -> `DropTargetKind::AppWindow` with app/window display label
pub fn probe_drop_target_at_cursor() -> DropTargetInfo {
    #[cfg(windows)]
    {
        windows::probe_drop_target_at_cursor()
    }
    #[cfg(target_os = "macos")]
    {
        macos::probe_drop_target_at_cursor()
    }
    #[cfg(target_os = "linux")]
    {
        linux::probe_drop_target_at_cursor()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        DropTargetInfo::default()
    }
}

/// Decode an RFC 8089 `file://` URI (including UTF-8 percent-encoded non-ASCII paths,
/// Windows drive URIs like `file:///C:/Users/admin/%E6%A1%8C%E9%9D%A2`, and UNC URIs
/// like `file://server/share/folder`) into a native local `PathBuf`.
pub fn decode_file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    let rest = if let Some(r) = trimmed.strip_prefix("file://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("FILE://") {
        r
    } else {
        return None;
    };

    // Separate host vs path component:
    // - `file:///Users/wen/Desktop` -> rest = `/Users/wen/Desktop` (empty host)
    // - `file://localhost/Users/wen/Desktop` -> rest = `localhost/Users/wen/Desktop`
    // - `file://fileserver/share/dir` -> UNC path on Windows
    let (unc_host, raw_path) = if let Some(p) = rest.strip_prefix("localhost/") {
        (None, format!("/{p}"))
    } else if rest.starts_with('/') {
        (None, rest.to_string())
    } else if let Some(slash) = rest.find('/') {
        (Some(&rest[..slash]), rest[slash..].to_string())
    } else {
        return None;
    };

    // Strip any query/fragment just in case
    let raw_path = raw_path
        .split(['?', '#'])
        .next()
        .unwrap_or(&raw_path);

    let decoded = percent_decode_utf8(raw_path)?;

    if let Some(host) = unc_host {
        if !host.is_empty() {
            let unc = format!("\\\\{}{}", host, decoded.replace('/', "\\"));
            return Some(PathBuf::from(unc));
        }
    }

    // Handle Windows drive paths `/C:/foo/bar` -> `C:\foo\bar`
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        let win_str = decoded[1..].replace('/', "\\");
        let cleaned = win_str.trim_end_matches('\\');
        // Keep trailing slash on drive root like `C:\`
        if cleaned.len() == 2 && cleaned.ends_with(':') {
            return Some(PathBuf::from(format!("{cleaned}\\")));
        }
        return Some(PathBuf::from(cleaned));
    }

    // POSIX path: trim trailing slash except for root `/`
    if decoded.len() > 1 && decoded.ends_with('/') {
        Some(PathBuf::from(decoded.trim_end_matches('/')))
    } else {
        Some(PathBuf::from(decoded))
    }
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Produce a clean, readable compact label for a directory path in floating HUD cards,
/// replacing the user home directory with `~` and middle-ellipsizing overly deep trees.
pub fn shorten_display_path(path: &Path) -> String {
    let raw = path.to_string_lossy().to_string();
    let mut display = raw.clone();
    if let Some(home) = dirs::home_dir() {
        let home_str = home.to_string_lossy().to_string();
        if !home_str.is_empty() && raw.starts_with(&home_str) {
            let tail = &raw[home_str.len()..];
            if tail.is_empty() {
                display = "~".to_string();
            } else if tail.starts_with('/') || tail.starts_with('\\') {
                display = format!("~{tail}");
            }
        }
    }
    let char_count = display.chars().count();
    if char_count <= 40 {
        return display;
    }
    let sep = if display.contains('\\') { '\\' } else { '/' };
    let parts: Vec<&str> = display.split(sep).filter(|s| !s.is_empty()).collect();
    if parts.len() >= 3 {
        let head = if display.starts_with('~') {
            "~".to_string()
        } else if display.starts_with('/') {
            format!("/{}", parts[0])
        } else {
            parts[0].to_string()
        };
        let tail = format!("{}{}{}", parts[parts.len() - 2], sep, parts[parts.len() - 1]);
        return format!("{head}{sep}…{sep}{tail}");
    }
    let kept: String = display
        .chars()
        .rev()
        .take(37)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("…{kept}")
}

/// Helper to build a `DropTargetInfo` for Desktop when `dirs::desktop_dir()` exists.
#[allow(dead_code)]
pub(crate) fn desktop_drop_target(app_name: &str) -> DropTargetInfo {
    let dir = dirs::desktop_dir();
    DropTargetInfo {
        kind: DropTargetKind::Desktop,
        directory_path: dir.as_ref().map(|p| p.to_string_lossy().to_string()),
        display_label: "桌面 (Desktop)".to_string(),
        app_name: app_name.to_string(),
    }
}

/// Detect whether the cursor is currently directly over the OS Desktop wallpaper/icons
/// (not covered by an application window), used to decide whether cross-screen dropped
/// files should land directly onto the Desktop folder.
pub fn is_cursor_over_desktop() -> bool {
    #[cfg(windows)]
    {
        windows::is_cursor_over_desktop()
    }
    #[cfg(target_os = "macos")]
    {
        macos::is_cursor_over_desktop()
    }
    #[cfg(target_os = "linux")]
    {
        linux::is_cursor_over_desktop()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// Bring the top-level window currently under the cursor to the foreground so a
/// cross-screen file drop paste (`Ctrl+V` / `Cmd+V`) lands in the hovered window.
pub fn focus_window_under_cursor() {
    #[cfg(windows)]
    {
        windows::focus_window_under_cursor();
    }
    #[cfg(target_os = "macos")]
    {
        macos::focus_window_under_cursor();
    }
    #[cfg(target_os = "linux")]
    {
        linux::focus_window_under_cursor();
    }
}

/// Detect whether the foreground window on this machine is a fullscreen application
/// (such as a fullscreen game, video player, or presentation) so edge-crossing can auto-lock.
pub fn is_foreground_fullscreen() -> bool {
    #[cfg(windows)]
    {
        windows::is_foreground_fullscreen()
    }
    #[cfg(target_os = "macos")]
    {
        macos::is_foreground_fullscreen()
    }
    #[cfg(target_os = "linux")]
    {
        linux::is_foreground_fullscreen()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// Read the current global cursor position `(x, y)` in virtual desktop coordinates.
pub fn get_cursor_position() -> (i32, i32) {
    #[cfg(windows)]
    {
        windows::get_cursor_position()
    }
    #[cfg(target_os = "macos")]
    {
        macos::get_cursor_position()
    }
    #[cfg(target_os = "linux")]
    {
        linux::get_cursor_position()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        (0, 0)
    }
}

/// Check whether the primary (left) mouse button is currently held down at the OS level.
/// Used for seamless cross-device floating Pin drag & carry-mode release detection.
pub fn is_left_button_down() -> bool {
    #[cfg(windows)]
    {
        windows::is_left_button_down()
    }
    #[cfg(target_os = "macos")]
    {
        macos::is_left_button_down()
    }
    #[cfg(target_os = "linux")]
    {
        linux::is_left_button_down()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// Opt out of OS background power throttling (Windows 11 EcoQoS / background timer throttling,
/// macOS App Nap) so minimizing the desktop window never stalls global hooks or LAN input routing.
pub fn disable_background_throttling() {
    #[cfg(windows)]
    {
        windows::disable_background_power_throttling();
    }
    #[cfg(target_os = "macos")]
    {
        macos::disable_app_nap();
    }
}

/// Returns `true` when the current process runs inside a Windows Remote Desktop (RDP) session.
/// Always `false` on non-Windows platforms.
pub fn is_remote_desktop_session() -> bool {
    #[cfg(windows)]
    {
        windows::is_remote_desktop_session()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Returns `true` when the active Windows input desktop is accessible for screen capture
/// (returns `false` on Lock Screen, UAC Secure Desktop, or disconnected RDP sessions).
/// Always `true` on non-Windows platforms.
pub fn is_input_desktop_accessible() -> bool {
    #[cfg(windows)]
    {
        windows::is_input_desktop_accessible()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Returns `true` when the current process runs with Windows Administrator elevation.
/// Always `false` on non-Windows platforms.
pub fn is_process_elevated() -> bool {
    #[cfg(windows)]
    {
        windows::is_process_elevated()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Returns `true` on Windows when the current foreground window belongs to an elevated
/// (Administrator) process while CrossLink itself is running non-elevated (UIPI blocks input).
/// Always `false` on non-Windows platforms or when CrossLink is already elevated.
pub fn is_foreground_elevated_blocked() -> bool {
    #[cfg(windows)]
    {
        windows::is_foreground_elevated_blocked()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Trigger the standard Windows UAC elevation prompt (`ShellExecuteW` with `"runas"`) to
/// relaunch the current executable as Administrator, passing `--wait-pid <current_pid>` so the
/// elevated instance waits cleanly for the non-elevated process to release sockets & hooks.
pub fn relaunch_as_admin() -> Result<(), InputError> {
    #[cfg(windows)]
    {
        windows::relaunch_as_admin()
    }
    #[cfg(not(windows))]
    {
        Err(InputError::Unsupported(
            "仅 Windows 支持以管理员身份重启".into(),
        ))
    }
}

/// Parse an optional `--wait-pid <pid>` CLI flag passed during an admin relaunch handoff.
#[cfg(any(windows, test))]
pub(crate) fn parse_wait_pid<I, S>(args: I) -> Option<u32>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg.as_ref() == "--wait-pid" {
            let next = iter.next()?;
            return next.as_ref().trim().parse::<u32>().ok().filter(|&p| p > 0);
        }
    }
    None
}

/// If launched with `--wait-pid <pid>` (during an elevated relaunch), wait up to 5 seconds
/// for the previous non-elevated instance to shut down cleanly before acquiring ports/files.
pub fn wait_for_relaunch_parent_if_requested() {
    #[cfg(windows)]
    {
        if let Some(pid) = parse_wait_pid(std::env::args().skip(1)) {
            windows::wait_for_process_exit(pid, 5000);
        }
    }
}

/// Immediately lock the local OS desktop/screen (used by Sync Lock).
pub fn lock_workstation() -> Result<(), InputError> {
    #[cfg(windows)]
    {
        windows::lock_workstation()
    }
    #[cfg(target_os = "macos")]
    {
        macos::lock_workstation()
    }
    #[cfg(target_os = "linux")]
    {
        linux::lock_workstation()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err(InputError::Unsupported("Unsupported OS".into()))
    }
}

/// Capture the active browser tab URL for Cross-OS Handoff if a browser is focused.
pub fn capture_active_browser_url() -> Option<(HandoffKind, String)> {
    #[cfg(windows)]
    {
        windows::capture_active_browser_url()
    }
    #[cfg(target_os = "macos")]
    {
        macos::capture_active_browser_url()
    }
    #[cfg(target_os = "linux")]
    {
        linux::capture_active_browser_url()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// Safely open an `http://` or `https://` URL in the OS default browser (blocks non-HTTP schemes).
pub fn open_url_in_default_browser(url: &str) -> Result<(), InputError> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(InputError::Unsupported(
            "安全限制：仅允许跨机打开 http:// 或 https:// 网页链接".into(),
        ));
    }
    #[cfg(windows)]
    {
        windows::open_url_in_default_browser(trimmed)
    }
    #[cfg(target_os = "macos")]
    {
        macos::open_url_in_default_browser(trimmed)
    }
    #[cfg(target_os = "linux")]
    {
        linux::open_url_in_default_browser(trimmed)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err(InputError::Unsupported("Unsupported OS".into()))
    }
}

/// Open OS accessibility/input permission settings (used on macOS after updates).
pub fn open_accessibility_settings() {
    #[cfg(windows)]
    {
        windows::open_accessibility_settings();
    }
    #[cfg(target_os = "macos")]
    {
        macos::open_accessibility_settings();
    }
    #[cfg(target_os = "linux")]
    {
        linux::open_accessibility_settings();
    }
}

/// Repair macOS permissions, preserving working Accessibility grants.
/// Only a manual repair may touch an unsigned bundle or reset stale permissions.
pub fn repair_accessibility_permissions(force_resign: bool) -> Result<String, InputError> {
    #[cfg(windows)]
    {
        windows::repair_accessibility_permissions(force_resign)
    }
    #[cfg(target_os = "macos")]
    {
        macos::repair_accessibility_permissions(force_resign)
    }
    #[cfg(target_os = "linux")]
    {
        linux::repair_accessibility_permissions(force_resign)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = force_resign;
        Ok("无需修复".to_string())
    }
}

/// Utility to apply optional Cmd/Ctrl swap before platform injection.
pub(crate) fn maybe_swap_key(code: KeyCode, swap: bool) -> KeyCode {
    if swap {
        code.swap_ctrl_meta()
    } else {
        code
    }
}

/// Helper enum conversion sanity kept available for backends.
#[allow(dead_code)]
pub(crate) fn all_mouse_buttons() -> [MouseButton; 5] {
    [
        MouseButton::Left,
        MouseButton::Right,
        MouseButton::Middle,
        MouseButton::Back,
        MouseButton::Forward,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_unix_and_unicode_file_uris() {
        assert_eq!(
            decode_file_uri_to_path("file:///Users/wen/Documents/My%20Folder/"),
            Some(PathBuf::from("/Users/wen/Documents/My Folder"))
        );
        assert_eq!(
            decode_file_uri_to_path("file:///Users/wen/%E9%A1%B9%E7%9B%AE%E7%B4%A0%E6%9D%90/"),
            Some(PathBuf::from("/Users/wen/项目素材"))
        );
        assert_eq!(
            decode_file_uri_to_path("file://localhost/tmp/test"),
            Some(PathBuf::from("/tmp/test"))
        );
    }

    #[test]
    fn decodes_windows_drive_and_unc_file_uris() {
        assert_eq!(
            decode_file_uri_to_path("file:///C:/Users/admin/Documents/%E5%B7%A5%E4%BD%9C/2026"),
            Some(PathBuf::from("C:\\Users\\admin\\Documents\\工作\\2026"))
        );
        assert_eq!(
            decode_file_uri_to_path("file:///D:/work/"),
            Some(PathBuf::from("D:\\work"))
        );
        assert_eq!(
            decode_file_uri_to_path("file:///C:/"),
            Some(PathBuf::from("C:\\"))
        );
        assert_eq!(
            decode_file_uri_to_path("file://nas/media/clips"),
            Some(PathBuf::from("\\\\nas\\media\\clips"))
        );
    }

    #[test]
    fn probe_drop_target_executes_safely() {
        let info = probe_drop_target_at_cursor();
        assert!(!info.display_label.is_empty());
    }

    #[test]
    fn hotkey_parse_pack_and_match_roundtrip() {
        let def = parse_hotkey_string("Ctrl+Alt+A").expect("default hotkey");
        assert_eq!(def, HotkeySpec::default_snip());
        assert_eq!(format_hotkey_spec(&def), "Ctrl+Alt+A");
        let packed = HotkeySpec::pack(Some(def));
        assert!(HotkeySpec::matches_packed(
            packed,
            true,
            true,
            false,
            false,
            KeyCode::KeyA
        ));
        assert!(!HotkeySpec::matches_packed(
            packed,
            true,
            true,
            true,
            false,
            KeyCode::KeyA
        ));
        assert!(!HotkeySpec::matches_packed(
            packed,
            true,
            true,
            false,
            false,
            KeyCode::KeyB
        ));

        let cmd_s = parse_hotkey_string("Cmd+Shift+4").expect("cmd+shift+4");
        assert!(cmd_s.meta && cmd_s.shift && !cmd_s.ctrl && !cmd_s.alt);
        assert_eq!(cmd_s.key, KeyCode::Digit4);
        assert_eq!(format_hotkey_spec(&cmd_s), "Shift+Meta+4");

        let f1 = parse_hotkey_string("F1").expect("standalone F1");
        assert_eq!(f1.key, KeyCode::F1);
        assert!(parse_hotkey_string("A").is_none());
        assert!(parse_hotkey_string("disabled").is_none());
        assert!(!HotkeySpec::matches_packed(
            HotkeySpec::pack(None),
            true,
            true,
            false,
            false,
            KeyCode::KeyA
        ));
    }

    #[test]
    fn parses_relaunch_wait_pid_flag() {
        assert_eq!(parse_wait_pid(["--wait-pid", "4242"]), Some(4242));
        assert_eq!(
            parse_wait_pid(["--foo", "--wait-pid", "108", "--bar"]),
            Some(108)
        );
        assert_eq!(parse_wait_pid(["--wait-pid", "0"]), None);
        assert_eq!(parse_wait_pid(["--wait-pid", "not-a-pid"]), None);
        assert_eq!(parse_wait_pid(["--wait-pid"]), None);
        assert_eq!(parse_wait_pid(["--other"]), None);
    }
}
