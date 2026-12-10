use crosslink_protocol::{Edge, InputEvent, KeyCode, MouseButton, OsKind, ScreenInfo};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use thiserror::Error;

#[cfg(windows)]
mod windows;
#[cfg(target_os = "macos")]
mod macos;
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

#[derive(Debug, Clone)]
pub enum CapturedEvent {
    /// Emitted in local monitoring mode so the engine can detect screen edges.
    LocalMouseMove { x: i32, y: i32 },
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
    /// Emergency fail-safe hotkey (`Ctrl + Alt + Esc`) triggered inside the OS hook.
    EmergencyRelease,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformDiagnostics {
    pub os: OsKind,
    pub display_server: String,
    pub capture_ready: bool,
    pub inject_ready: bool,
    pub warnings: Vec<String>,
}

/// Control handle for a running native input capture thread.
pub trait InputCaptureHandle: Send + Sync {
    /// Switch into remote capture mode: suppresses local input delivery and emits
    /// relative mouse deltas + keyboard/button events anchored at `(anchor_x, anchor_y)`.
    fn enter_remote_mode(&self, anchor_x: i32, anchor_y: i32);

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

    /// Stop hooks cleanly and terminate the native capture thread.
    fn stop(&self);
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
