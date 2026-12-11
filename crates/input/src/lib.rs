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

    /// Read the currently held modifier keys (used for Edge Modifier Gate).
    fn active_modifiers(&self) -> ModifierState {
        ModifierState::default()
    }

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

/// Automatically repair macOS bundle signature (`codesign --force --deep --sign -`),
/// clear quarantine (`xattr -cr`), reset stale TCC entries (`tccutil reset Accessibility`),
/// and trigger the native macOS Accessibility prompt.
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
}
