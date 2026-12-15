use super::*;
use crosslink_protocol::MonitorRect;
#[cfg(not(target_os = "macos"))]
use std::sync::OnceLock;
use tauri::ipc::Response as IpcResponse;

const DESKTOP_WINDOW_LABEL: &str = "desktop";
const MAX_DESKTOP_WINDOWS: usize = 4;

#[cfg(not(target_os = "macos"))]
fn desktop_window_gate() -> &'static tokio::sync::Mutex<()> {
    static GATE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[cfg(not(target_os = "macos"))]
fn reusable_label(display_index: usize) -> String {
    if display_index == 0 {
        DESKTOP_WINDOW_LABEL.to_string()
    } else {
        format!("desktop-ext-{display_index}")
    }
}

fn desktop_url(display_index: usize) -> String {
    if display_index == 0 {
        "index.html#desktop".to_string()
    } else {
        format!("index.html#desktop?display={display_index}")
    }
}

/// Parse a desktop viewer window label into `(bound_session_id, display_index)`.
/// - `"desktop"` -> `(None, 0)` (reusable primary display)
/// - `"desktop-ext-{i}"` -> `(None, i)` (reusable extended display `1..4`)
/// - `"desktop-{session_id}-{i}"` -> `(Some(session_id), i)` (macOS per-session display `0..4`)
/// - `"desktop-{session_id}"` -> `(Some(session_id), 0)` (legacy macOS single-display fallback)
fn parse_desktop_window(label: &str) -> Result<(Option<&str>, usize), String> {
    if label == DESKTOP_WINDOW_LABEL {
        return Ok((None, 0));
    }
    if let Some(ext) = label.strip_prefix("desktop-ext-") {
        if let Ok(idx) = ext.parse::<usize>() {
            if (1..MAX_DESKTOP_WINDOWS).contains(&idx) {
                return Ok((None, idx));
            }
        }
        return Err("窗口不匹配".into());
    }
    if let Some(rest) = label.strip_prefix("desktop-") {
        if let Some((bound, tail)) = rest.rsplit_once('-') {
            if !bound.is_empty() && tail.len() == 1 {
                if let Ok(idx) = tail.parse::<usize>() {
                    if idx < MAX_DESKTOP_WINDOWS {
                        return Ok((Some(bound), idx));
                    }
                }
            }
        }
        if !rest.is_empty() {
            return Ok((Some(rest), 0));
        }
    }
    Err("窗口不匹配".into())
}

fn validate_desktop_session_window(
    label: &str,
    id: &str,
    requested_display: Option<u32>,
) -> Result<usize, String> {
    let (bound, idx) = parse_desktop_window(label)?;
    if let Some(bound_id) = bound {
        if bound_id != id {
            return Err("窗口不匹配".into());
        }
    }
    if let Some(req) = requested_display {
        if req as usize != idx {
            return Err("窗口不匹配".into());
        }
    }
    Ok(idx)
}

#[cfg(not(target_os = "macos"))]
fn build_reusable_desktop_window(
    app: &AppHandle,
    display_index: usize,
) -> Result<tauri::WebviewWindow, tauri::Error> {
    let label = reusable_label(display_index);
    if let Some(existing) = app.get_webview_window(&label) {
        return Ok(existing);
    }
    let url = desktop_url(display_index);
    WebviewWindowBuilder::new(app, &label, WebviewUrl::App(url.into()))
        .title("CrossLink · 无屏模式")
        .decorations(false)
        .always_on_top(true)
        .resizable(false)
        .shadow(false)
        .focused(false)
        .visible(false)
        .skip_taskbar(true)
        .build()
}

fn hide_desktop_window(window: &tauri::WebviewWindow) {
    if window.hide().is_err() {
        tracing::warn!("无屏窗口隐藏失败 ({})", window.label());
    }
    #[cfg(windows)]
    {
        // Belt-and-suspenders: if Tao's cached WindowFlags::VISIBLE ever disagreed with Win32,
        // ensure the HWND is never left topmost and visible over the Host desktop.
        if window.is_visible().unwrap_or(false) {
            use windows_sys::Win32::Foundation::HWND;
            use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
            if let Ok(hwnd) = window.hwnd() {
                unsafe {
                    ShowWindow(hwnd.0 as HWND, SW_HIDE);
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn hide_all_reusable_desktop_windows(app: &AppHandle) {
    for idx in 0..MAX_DESKTOP_WINDOWS {
        if let Some(w) = app.get_webview_window(&reusable_label(idx)) {
            hide_desktop_window(&w);
        }
    }
}

fn position_and_show_desktop_window(
    window: &tauri::WebviewWindow,
    monitor: &MonitorRect,
    focus: bool,
    single_display: bool,
) -> bool {
    let _ = window.unminimize();
    let w = monitor.width.max(2) as u32;
    let h = monitor.height.max(2) as u32;

    #[cfg(windows)]
    {
        let _ = single_display;
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        };
        // Move to the target monitor while hidden so any mixed-DPI `WM_DPICHANGED` settles first.
        let _ = window.set_position(PhysicalPosition::new(monitor.x, monitor.y));
        let _ = window.set_size(PhysicalSize::new(w, h));
        // CRITICAL: Always show via Tauri's `window.show()` (never raw `SWP_SHOWWINDOW` beforehand!)
        // so Tao updates `WindowFlags::VISIBLE = true`. Otherwise `window.set_focus()` and
        // `window.hide()` become silent no-ops in Tao's flag-diff logic!
        if window.show().is_err() {
            return false;
        }
        if let Ok(hwnd) = window.hwnd() {
            let flags = SWP_FRAMECHANGED | if focus { 0 } else { SWP_NOACTIVATE };
            unsafe {
                SetWindowPos(
                    hwnd.0 as HWND,
                    HWND_TOPMOST,
                    monitor.x,
                    monitor.y,
                    w as i32,
                    h as i32,
                    flags,
                );
            }
        }
        if focus {
            // Foreground display 0 so WebView2 applies hardware cursor shape changes
            // immediately even while stationary and keeps full 60/120fps compositor pacing.
            let _ = window.set_focus();
        }
        window.is_visible().unwrap_or(false)
    }

    #[cfg(target_os = "macos")]
    {
        let _ = focus;
        if single_display {
            let _ = window.set_fullscreen(true);
            return window.show().is_ok() && window.is_visible().unwrap_or(false);
        }
        let _ = window.set_visible_on_all_workspaces(true);
        let _ = window.set_position(LogicalPosition::new(monitor.x as f64, monitor.y as f64));
        let _ = window.set_size(LogicalSize::new(w as f64, h as f64));
        window.show().is_ok() && window.is_visible().unwrap_or(false)
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = (focus, single_display);
        let _ = window.set_position(PhysicalPosition::new(monitor.x, monitor.y));
        let _ = window.set_size(PhysicalSize::new(w, h));
        window.show().is_ok() && window.is_visible().unwrap_or(false)
    }
}

/// Pre-warm hidden `#desktop` WebView2 windows off the UI thread (1 per attached Host display,
/// up to 4) so edge-crossing into single- or multi-monitor headless mode skips the WebView2
/// cold-boot delay.
pub(super) fn warm_window(app: AppHandle, count: usize) {
    #[cfg(not(target_os = "macos"))]
    {
        let target_count = count.clamp(1, MAX_DESKTOP_WINDOWS);
        if (0..target_count).all(|idx| app.get_webview_window(&reusable_label(idx)).is_some()) {
            return;
        }
        tauri::async_runtime::spawn(async move {
            let _guard = desktop_window_gate().lock().await;
            for idx in 0..target_count {
                if app.get_webview_window(&reusable_label(idx)).is_some() {
                    continue;
                }
                let app_c = app.clone();
                let res =
                    tokio::task::spawn_blocking(move || build_reusable_desktop_window(&app_c, idx))
                        .await;
                if let Ok(Err(e)) = res {
                    tracing::debug!("无屏预热窗口 #{idx} 创建失败: {e}");
                }
            }
        });
    }
    #[cfg(target_os = "macos")]
    let _ = (app, count);
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
pub(super) async fn open_display_manager(window: tauri::WebviewWindow) -> Result<bool, String> {
    if window.label() != "main" {
        return Err("请在工作机本地选择管理工具".into());
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    return display_driver::select_and_open(window).await;
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    Err("该版本的显示管理器仅支持 Windows x64".into())
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
pub(super) async fn allow_desktop(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    allowed: bool,
    generation: String,
) -> Result<EngineSnapshot, String> {
    if window.label() != "main" {
        return Err("只能在本机控制台更改授权".into());
    }
    state.engine.allow_desktop(allowed, generation).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
pub(super) async fn set_desktop_auto_allow(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    enabled: bool,
    generation: String,
) -> Result<EngineSnapshot, String> {
    if window.label() != "main" {
        return Err("只能在本机控制台更改授权".into());
    }
    state
        .engine
        .set_desktop_auto_allow(enabled, generation)
        .await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
pub(super) async fn desktop_wait_session(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    after_id: String,
    supports_h264: Option<bool>,
    max_width: Option<u32>,
    max_height: Option<u32>,
    display_index: Option<u32>,
) -> Result<String, String> {
    let (bound, idx) = parse_desktop_window(window.label())?;
    if let Some(req) = display_index {
        if req as usize != idx {
            return Err("窗口不匹配".into());
        }
    }
    if let (Some(h264), Some(mw), Some(mh)) = (supports_h264, max_width, max_height) {
        state.engine.set_desktop_viewer_caps_for(idx, h264, mw, mh, 60);
    }
    if let Some(bound_id) = bound {
        if after_id == bound_id || state.engine.viewer_active(bound_id).is_none() {
            return Err("会话已结束".into());
        }
        return Ok(bound_id.to_owned());
    }
    state
        .engine
        .wait_desktop_session_for(&after_id, idx)
        .await
        .ok_or_else(|| "应用正在退出".into())
}

/// Binary long-poll stream delivery (36-byte LE header + raw H.264 Annex-B or JPEG bytes):
/// `[0..8] seq: u64 LE`
/// `[8] kind: u8 (1 = H264, 2 = JPEG, 3 = Heartbeat)`
/// `[9] flags: u8 (bit0 = has_cursor, bit1 = is_keyframe / is_still_refresh)`
/// `[10..12] reserved: u16`
/// `[12..16] width: u32 LE`
/// `[16..20] height: u32 LE`
/// `[20..28] timestamp_us: u64 LE`
/// `[28..32] cx: f32 LE`
/// `[32..36] cy: f32 LE`
/// `[36..] raw payload`
#[tauri::command]
pub(super) async fn desktop_frame(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
    after: u64,
    rendered: u64,
    request_keyframe: Option<bool>,
    display_index: Option<u32>,
) -> Result<IpcResponse, String> {
    let idx = validate_desktop_session_window(window.label(), &id, display_index)?;
    let pkt = state
        .engine
        .wait_desktop_packet_for(&id, idx, after, rendered, request_keyframe.unwrap_or(false))
        .await
        .map_err(|_| "会话已结束".to_string())?;
    tracing::trace!(target: "crosslink_count", frame_received = 1u64);

    let (kind_byte, extra_flag, width, height, ts_us, rect_hdr, payload): (
        u8,
        u8,
        u32,
        u32,
        u64,
        Option<[u32; 4]>,
        &[u8],
    ) = match &pkt.kind {
        crosslink_engine::ViewerPacketKind::H264 {
            width,
            height,
            timestamp_us,
            is_keyframe,
            data,
        } => (
            1u8,
            if *is_keyframe { 2u8 } else { 0u8 },
            *width,
            *height,
            *timestamp_us,
            None,
            data.as_ref(),
        ),
        crosslink_engine::ViewerPacketKind::Jpeg {
            width,
            height,
            is_still_refresh,
            data,
        } => (
            2u8,
            if *is_still_refresh { 2u8 } else { 0u8 },
            *width,
            *height,
            0u64,
            None,
            data.as_ref(),
        ),
        crosslink_engine::ViewerPacketKind::Heartbeat => (3u8, 0u8, 0, 0, 0, None, &[]),
        crosslink_engine::ViewerPacketKind::Patch {
            frame_w,
            frame_h,
            x,
            y,
            width,
            height,
            is_png,
            data,
        } => (
            4u8,
            if *is_png { 2u8 } else { 0u8 },
            *frame_w,
            *frame_h,
            0u64,
            Some([*x, *y, *width, *height]),
            data.as_ref(),
        ),
    };

    let (cur_flag, cx, cy) = match pkt.cursor {
        Some((x, y)) => (1u8, x, y),
        None => (0u8, 0.0f32, 0.0f32),
    };
    let flags = cur_flag | extra_flag;

    let extra_len = if rect_hdr.is_some() { 16 } else { 0 };
    let mut out = Vec::with_capacity(36 + extra_len + payload.len());
    out.extend_from_slice(&pkt.seq.to_le_bytes());
    out.push(kind_byte);
    out.push(flags);
    out.extend_from_slice(&[0u8; 2]);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&ts_us.to_le_bytes());
    out.extend_from_slice(&cx.to_le_bytes());
    out.extend_from_slice(&cy.to_le_bytes());
    if let Some([rx, ry, rw, rh]) = rect_hdr {
        out.extend_from_slice(&rx.to_le_bytes());
        out.extend_from_slice(&ry.to_le_bytes());
        out.extend_from_slice(&rw.to_le_bytes());
        out.extend_from_slice(&rh.to_le_bytes());
    }
    out.extend_from_slice(payload);
    Ok(IpcResponse::new(out))
}

/// Binary long-poll live cursor & OS cursor-shape delivery:
/// `[0..4]   seq: u32 LE`
/// `[4..8]   x: f32 LE`
/// `[8..12]  y: f32 LE`
/// `[12]     flags: u8 (bit0 = native_cursor_mode)`
/// `[13]     shape_kind: u8 (0=Default, 1=Text, 2=Pointer, ..., 13=Hidden, 14=Custom)`
/// `[14..16] reserved: u16`
/// When `shape_kind == 14`:
/// `[16..18] hotspot_x: u16 LE`
/// `[18..20] hotspot_y: u16 LE`
/// `[20..22] width: u16 LE`
/// `[22..24] height: u16 LE`
/// `[24..]   RGBA PNG bytes`
#[tauri::command]
pub(super) async fn desktop_cursor(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
    after_seq: u32,
    display_index: Option<u32>,
) -> Result<IpcResponse, String> {
    let idx = validate_desktop_session_window(window.label(), &id, display_index)?;
    let upd = state
        .engine
        .wait_desktop_cursor_state_for(&id, idx, after_seq)
        .await
        .map_err(|_| "会话已结束".to_string())?;
    tracing::trace!(target: "crosslink_count", desktop_cursor = 1u64);
    let flags: u8 = if upd.native_cursor { 1 } else { 0 };
    let (shape_kind, custom): (u8, Option<(u16, u16, u16, u16, &[u8])>) = match &upd.shape {
        crosslink_protocol::DesktopCursorShape::Default => (0, None),
        crosslink_protocol::DesktopCursorShape::Text => (1, None),
        crosslink_protocol::DesktopCursorShape::Pointer => (2, None),
        crosslink_protocol::DesktopCursorShape::Crosshair => (3, None),
        crosslink_protocol::DesktopCursorShape::Wait => (4, None),
        crosslink_protocol::DesktopCursorShape::Progress => (5, None),
        crosslink_protocol::DesktopCursorShape::Move => (6, None),
        crosslink_protocol::DesktopCursorShape::NsResize => (7, None),
        crosslink_protocol::DesktopCursorShape::EwResize => (8, None),
        crosslink_protocol::DesktopCursorShape::NwseResize => (9, None),
        crosslink_protocol::DesktopCursorShape::NeswResize => (10, None),
        crosslink_protocol::DesktopCursorShape::NotAllowed => (11, None),
        crosslink_protocol::DesktopCursorShape::Help => (12, None),
        crosslink_protocol::DesktopCursorShape::Hidden => (13, None),
        crosslink_protocol::DesktopCursorShape::Custom {
            hotspot_x,
            hotspot_y,
            width,
            height,
            png,
        } => (14, Some((*hotspot_x, *hotspot_y, *width, *height, png.as_slice()))),
    };
    let extra = custom.map(|(_, _, _, _, png)| 8 + png.len()).unwrap_or(0);
    let mut out = Vec::with_capacity(16 + extra);
    out.extend_from_slice(&upd.seq.to_le_bytes());
    out.extend_from_slice(&upd.x.to_le_bytes());
    out.extend_from_slice(&upd.y.to_le_bytes());
    out.push(flags);
    out.push(shape_kind);
    out.extend_from_slice(&[0u8; 2]);
    if let Some((hx, hy, w, h, png)) = custom {
        out.extend_from_slice(&hx.to_le_bytes());
        out.extend_from_slice(&hy.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(png);
    }
    Ok(IpcResponse::new(out))
}

#[tauri::command]
pub(super) async fn desktop_rendered(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: Option<String>,
    seq: u64,
    display_index: Option<u32>,
) -> Result<(), String> {
    let (resolved_id, idx) = match id {
        Some(explicit) => {
            let idx = validate_desktop_session_window(window.label(), &explicit, display_index)?;
            (explicit, idx)
        }
        None => {
            let (bound, idx) = parse_desktop_window(window.label())?;
            if let Some(req) = display_index {
                if req as usize != idx {
                    return Err("窗口不匹配".into());
                }
            }
            (bound.ok_or("窗口不匹配")?.to_owned(), idx)
        }
    };
    if seq == 0 || !state.engine.confirm_frame_for(&resolved_id, idx, seq) {
        tracing::trace!(target: "crosslink_count", frame_dropped = 1u64);
        state.engine.dismiss_view(&resolved_id);
        return Err("画面已失效".into());
    }
    Ok(())
}

pub(super) async fn present(
    app: AppHandle,
    engine: Arc<KvmEngine>,
    id: String,
    monitors: Vec<MonitorRect>,
) {
    if monitors.is_empty() || engine.viewer_active(&id).is_none() {
        engine.dismiss_view(&id);
        #[cfg(not(target_os = "macos"))]
        if engine.current_viewer_id().is_none() {
            hide_all_reusable_desktop_windows(&app);
        }
        return;
    }
    let count = monitors.len().min(MAX_DESKTOP_WINDOWS);
    let target_monitors: Vec<MonitorRect> = monitors.into_iter().take(count).collect();
    let use_macos_fullscreen = count == 1 && engine.local_monitor_count() <= 1;

    #[cfg(not(target_os = "macos"))]
    let windows: Vec<(String, tauri::WebviewWindow, MonitorRect)> = {
        let _guard = desktop_window_gate().lock().await;
        let mut out = Vec::with_capacity(count);
        for (idx, mon) in target_monitors.into_iter().enumerate() {
            let app_c = app.clone();
            let built =
                tokio::task::spawn_blocking(move || build_reusable_desktop_window(&app_c, idx))
                    .await;
            match built {
                Ok(Ok(w)) => out.push((reusable_label(idx), w, mon)),
                _ => {
                    tracing::warn!(
                        target: "crosslink_audit",
                        event = "desktop.present_ended",
                        display = idx as u64,
                        reason = "window_build_failed"
                    );
                    engine.fallback_or_dismiss_view(&id, "window_build_failed");
                    if engine.current_viewer_id().is_none() {
                        hide_all_reusable_desktop_windows(&app);
                    }
                    return;
                }
            }
        }
        out
    };

    #[cfg(target_os = "macos")]
    let windows: Vec<(String, tauri::WebviewWindow, MonitorRect)> = {
        let mut out = Vec::with_capacity(count);
        for (idx, mon) in target_monitors.into_iter().enumerate() {
            let lbl = format!("desktop-{id}-{idx}");
            let lbl_c = lbl.clone();
            let url = desktop_url(idx);
            let app_c = app.clone();
            let built = tokio::task::spawn_blocking(move || {
                let mut builder =
                    WebviewWindowBuilder::new(&app_c, &lbl_c, WebviewUrl::App(url.into()))
                        .title("CrossLink · 无屏模式")
                        .decorations(false)
                        .always_on_top(true)
                        .resizable(false)
                        .focused(false)
                        .visible(false)
                        .skip_taskbar(true);
                if use_macos_fullscreen {
                    builder = builder.fullscreen(true);
                }
                builder.build()
            })
            .await;
            match built {
                Ok(Ok(w)) => out.push((lbl, w, mon)),
                _ => {
                    for (_, existing, _) in out {
                        let _ = existing.destroy();
                    }
                    engine.fallback_or_dismiss_view(&id, "window_build_failed");
                    return;
                }
            }
        }
        out
    };

    let mut shown = false;
    while let Some(active) = engine.wait_viewer_state(&id, shown).await {
        if windows
            .iter()
            .any(|(lbl, _, _)| app.get_webview_window(lbl).is_none())
        {
            break;
        }
        if active && !shown {
            // Show extended displays first (no-activate) and display 0 last (focused),
            // so all monitors appear together and focus lands cleanly on display 0.
            let mut all_ok = true;
            for (idx, (_, win, mon)) in windows.iter().enumerate().rev() {
                if !position_and_show_desktop_window(win, mon, idx == 0, use_macos_fullscreen) {
                    all_ok = false;
                    break;
                }
            }
            if !all_ok || !engine.window_ready(&id) {
                let reason = if !all_ok {
                    "window_show_failed"
                } else {
                    "window_ready_rejected"
                };
                tracing::warn!(
                    target: "crosslink_audit",
                    event = "desktop.present_ended",
                    reason
                );
                for (_, win, _) in &windows {
                    hide_desktop_window(win);
                }
                if !all_ok {
                    engine.fallback_or_dismiss_view(&id, reason);
                }
                break;
            }
            shown = true;
        }
        if shown
            && windows
                .iter()
                .any(|(_, win, _)| !win.is_visible().unwrap_or(false))
        {
            tracing::warn!(
                target: "crosslink_audit",
                event = "desktop.present_ended",
                reason = "window_hidden"
            );
            break;
        }
    }

    engine.dismiss_view(&id);
    engine.emit_snapshot().await;

    #[cfg(not(target_os = "macos"))]
    {
        // Keep all WebView2 instances warm & hidden for instant next entry, unless a newer
        // session has already claimed the reusable desktop windows.
        if engine.current_viewer_id().is_none() {
            hide_all_reusable_desktop_windows(&app);
        }
    }

    #[cfg(target_os = "macos")]
    {
        for (lbl, win, _) in windows {
            if app.get_webview_window(&lbl).is_some() && win.destroy().is_err() {
                tracing::warn!("无屏窗口关闭失败 ({lbl})");
                if win.hide().is_err() {
                    tracing::warn!("无屏窗口隐藏失败 ({lbl})");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_validate_desktop_window_labels() {
        assert_eq!(parse_desktop_window("desktop").unwrap(), (None, 0));
        assert_eq!(parse_desktop_window("desktop-ext-1").unwrap(), (None, 1));
        assert_eq!(parse_desktop_window("desktop-ext-3").unwrap(), (None, 3));
        assert!(parse_desktop_window("desktop-ext-0").is_err());
        assert!(parse_desktop_window("desktop-ext-4").is_err());
        assert!(parse_desktop_window("main").is_err());

        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        assert_eq!(
            parse_desktop_window(&format!("desktop-{uuid}-0")).unwrap(),
            (Some(uuid), 0)
        );
        assert_eq!(
            parse_desktop_window(&format!("desktop-{uuid}-2")).unwrap(),
            (Some(uuid), 2)
        );
        assert_eq!(
            parse_desktop_window(&format!("desktop-{uuid}")).unwrap(),
            (Some(uuid), 0)
        );

        assert_eq!(
            validate_desktop_session_window("desktop-ext-1", uuid, Some(1)).unwrap(),
            1
        );
        assert!(validate_desktop_session_window("desktop-ext-1", uuid, Some(0)).is_err());
        assert_eq!(
            validate_desktop_session_window(&format!("desktop-{uuid}-1"), uuid, Some(1)).unwrap(),
            1
        );
        assert!(
            validate_desktop_session_window(&format!("desktop-{uuid}-1"), "other-id", Some(1))
                .is_err()
        );
    }
}
