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
) -> Result<String, String> {
    let label = window.label();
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

/// Binary long-poll frame delivery:
/// - Confirms `rendered` (when > 0) in the same IPC call, eliminating the second roundtrip.
/// - Wakes immediately via `tokio::sync::Notify` when a new frame arrives (zero 15ms polling).
/// - Returns raw bytes `[seq: u64 LE][flags: u8][0; 3][cx: f32 LE][cy: f32 LE][jpeg...]` via
///   `tauri::ipc::Response` (zero Base64, zero JSON serialization).
#[tauri::command]
pub(super) async fn desktop_frame(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
    after: u64,
    rendered: u64,
) -> Result<IpcResponse, String> {
    validate_desktop_session_window(window.label(), &id)?;
    let (seq, frame, cursor) = state
        .engine
        .wait_desktop_frame_raw(&id, after, rendered)
        .await
        .map_err(|_| "会话已结束".to_string())?;
    tracing::trace!(target: "crosslink_count", frame_received = 1u64);

    let mut out = Vec::with_capacity(20 + frame.jpeg.len());
    out.extend_from_slice(&seq.to_le_bytes());
    let (flags, cx, cy) = match cursor {
        Some((x, y)) => (1u8, x, y),
        None => (0u8, 0.0f32, 0.0f32),
    };
    out.push(flags);
    out.extend_from_slice(&[0u8; 3]);
    out.extend_from_slice(&cx.to_le_bytes());
    out.extend_from_slice(&cy.to_le_bytes());
    out.extend_from_slice(&frame.jpeg);
    Ok(IpcResponse::new(out))
}

/// Binary long-poll live cursor delivery `[seq: u32 LE][x: f32 LE][y: f32 LE]` for native-feeling
/// <4ms cursor feedback during active headless remote control.
#[tauri::command]
pub(super) async fn desktop_cursor(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
    after_seq: u32,
) -> Result<IpcResponse, String> {
    validate_desktop_session_window(window.label(), &id)?;
    let (seq, x, y) = state
        .engine
        .wait_desktop_cursor(&id, after_seq)
        .await
        .map_err(|_| "会话已结束".to_string())?;
    tracing::trace!(target: "crosslink_count", desktop_cursor = 1u64);
    let mut out = Vec::with_capacity(12);
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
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
            if window.show().is_err()
                || !window.is_visible().unwrap_or(false)
                || !engine.window_ready(&id)
            {
                break;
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
