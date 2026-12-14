use super::*;
#[cfg(not(target_os = "macos"))]
use std::sync::OnceLock;
use tauri::ipc::Response as IpcResponse;

const DESKTOP_WINDOW_LABEL: &str = "desktop";

#[cfg(not(target_os = "macos"))]
fn desktop_window_gate() -> &'static tokio::sync::Mutex<()> {
    static GATE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn validate_desktop_session_window(label: &str, id: &str) -> Result<(), String> {
    if let Some(bound) = label.strip_prefix("desktop-") {
        if bound == id {
            return Ok(());
        }
        return Err("窗口不匹配".into());
    }
    if label == DESKTOP_WINDOW_LABEL {
        return Ok(());
    }
    Err("窗口不匹配".into())
}

#[cfg(not(target_os = "macos"))]
fn build_reusable_desktop_window(app: &AppHandle) -> Result<tauri::WebviewWindow, tauri::Error> {
    if let Some(existing) = app.get_webview_window(DESKTOP_WINDOW_LABEL) {
        return Ok(existing);
    }
    WebviewWindowBuilder::new(
        app,
        DESKTOP_WINDOW_LABEL,
        WebviewUrl::App("index.html#desktop".into()),
    )
    .title("CrossLink · 无屏模式")
    .decorations(false)
    .always_on_top(true)
    .fullscreen(true)
    .focused(false)
    .visible(false)
    .skip_taskbar(true)
    .build()
}

/// Pre-warm a hidden `#desktop` WebView2 window off the UI thread so edge-crossing into
/// headless mode skips the 400-800ms WebView2 cold-boot delay.
pub(super) fn warm_window(app: AppHandle) {
    #[cfg(not(target_os = "macos"))]
    {
        if app.get_webview_window(DESKTOP_WINDOW_LABEL).is_some() {
            return;
        }
        tauri::async_runtime::spawn(async move {
            let _guard = desktop_window_gate().lock().await;
            if app.get_webview_window(DESKTOP_WINDOW_LABEL).is_some() {
                return;
            }
            let app_c = app.clone();
            let res = tokio::task::spawn_blocking(move || build_reusable_desktop_window(&app_c)).await;
            if let Ok(Err(e)) = res {
                tracing::debug!("无屏预热窗口创建失败: {e}");
            }
        });
    }
    #[cfg(target_os = "macos")]
    let _ = app;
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
pub(super) async fn desktop_wait_session(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    after_id: String,
    supports_h264: Option<bool>,
    max_width: Option<u32>,
    max_height: Option<u32>,
) -> Result<String, String> {
    let label = window.label();
    if let (Some(h264), Some(mw), Some(mh)) = (supports_h264, max_width, max_height) {
        if label == DESKTOP_WINDOW_LABEL || label.starts_with("desktop-") {
            state.engine.set_desktop_viewer_caps(h264, mw, mh, 60);
        }
    }
    if let Some(bound) = label.strip_prefix("desktop-") {
        if after_id == bound || state.engine.viewer_active(bound).is_none() {
            return Err("会话已结束".into());
        }
        return Ok(bound.to_owned());
    }
    if label != DESKTOP_WINDOW_LABEL {
        return Err("窗口不匹配".into());
    }
    state
        .engine
        .wait_desktop_session(&after_id)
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
) -> Result<IpcResponse, String> {
    validate_desktop_session_window(window.label(), &id)?;
    let pkt = state
        .engine
        .wait_desktop_packet(&id, after, rendered, request_keyframe.unwrap_or(false))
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
) -> Result<IpcResponse, String> {
    validate_desktop_session_window(window.label(), &id)?;
    let upd = state
        .engine
        .wait_desktop_cursor_state(&id, after_seq)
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
) -> Result<(), String> {
    let resolved_id = match id {
        Some(explicit) => {
            validate_desktop_session_window(window.label(), &explicit)?;
            explicit
        }
        None => window
            .label()
            .strip_prefix("desktop-")
            .ok_or("窗口不匹配")?
            .to_owned(),
    };
    if seq == 0 || !state.engine.confirm_frame(&resolved_id, seq) {
        tracing::trace!(target: "crosslink_count", frame_dropped = 1u64);
        state.engine.dismiss_view(&resolved_id);
        return Err("画面已失效".into());
    }
    Ok(())
}

pub(super) async fn present(app: AppHandle, engine: Arc<KvmEngine>, id: String) {
    if engine.viewer_active(&id).is_none() {
        return;
    }

    #[cfg(not(target_os = "macos"))]
    let (label, window) = {
        let _guard = desktop_window_gate().lock().await;
        let app_c = app.clone();
        let built = tokio::task::spawn_blocking(move || build_reusable_desktop_window(&app_c)).await;
        match built {
            Ok(Ok(w)) => (DESKTOP_WINDOW_LABEL.to_string(), w),
            _ => {
                engine.dismiss_view(&id);
                return;
            }
        }
    };

    #[cfg(target_os = "macos")]
    let (label, window) = {
        let lbl = format!("desktop-{id}");
        let lbl_c = lbl.clone();
        let app_c = app.clone();
        let built = tokio::task::spawn_blocking(move || {
            WebviewWindowBuilder::new(&app_c, &lbl_c, WebviewUrl::App("index.html#desktop".into()))
                .title("CrossLink · 无屏模式")
                .decorations(false)
                .always_on_top(true)
                .fullscreen(true)
                .focused(false)
                .visible(false)
                .skip_taskbar(true)
                .build()
        })
        .await;
        match built {
            Ok(Ok(w)) => (lbl, w),
            _ => {
                engine.dismiss_view(&id);
                return;
            }
        }
    };

    let mut shown = false;
    while let Some(active) = engine.wait_viewer_state(&id, shown).await {
        if app.get_webview_window(&label).is_none() {
            break;
        }
        if active && !shown {
            let _ = window.unminimize();
            if window.show().is_err()
                || !window.is_visible().unwrap_or(false)
                || !engine.window_ready(&id)
            {
                break;
            }
            #[cfg(windows)]
            {
                // Foreground the fullscreen headless window so WebView2 applies hardware cursor
                // shape changes immediately even while stationary and keeps full 60/120fps pacing.
                let _ = window.set_focus();
            }
            shown = true;
        }
        if shown && !window.is_visible().unwrap_or(false) {
            break;
        }
    }

    engine.dismiss_view(&id);
    engine.emit_snapshot().await;

    #[cfg(not(target_os = "macos"))]
    {
        // Keep the WebView2 instance warm & hidden for instant next entry, unless a newer
        // session has already claimed the reusable desktop window.
        if engine.current_viewer_id().is_none() {
            if let Some(w) = app.get_webview_window(&label) {
                if w.hide().is_err() {
                    tracing::warn!("无屏窗口隐藏失败");
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if app.get_webview_window(&label).is_some() && window.destroy().is_err() {
            tracing::warn!("无屏窗口关闭失败");
            if window.hide().is_err() {
                tracing::warn!("无屏窗口隐藏失败");
            }
        }
    }
}
