use super::*;
use crosslink_engine::ViewFrame;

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
pub(super) async fn desktop_frame(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    after: u64,
) -> Result<Option<ViewFrame>, String> {
    let id = window.label().strip_prefix("desktop-").ok_or("窗口不匹配")?;
    if state.engine.viewer_active(id).is_none() { return Err("会话已结束".into()); }
    let frame = state.engine.next_desktop_frame(id, after);
    if frame.is_some() {
        tracing::trace!(target: "crosslink_count", frame_received = 1u64);
    }
    Ok(frame)
}

#[tauri::command]
pub(super) async fn desktop_rendered(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    seq: u64,
) -> Result<(), String> {
    let id = window.label().strip_prefix("desktop-").ok_or("窗口不匹配")?;
    if seq == 0 || !state.engine.confirm_frame(id, seq) {
        tracing::trace!(target: "crosslink_count", frame_dropped = 1u64);
        state.engine.dismiss_view(id);
        return Err("画面已失效".into());
    }
    Ok(())
}

pub(super) async fn present(app: AppHandle, engine: Arc<KvmEngine>, id: String) {
    if engine.viewer_active(&id).is_none() { return; }
    let label = format!("desktop-{id}");
    let window = WebviewWindowBuilder::new(&app, &label, WebviewUrl::App("index.html#desktop".into()))
        .title("CrossLink · 无屏模式")
        .decorations(false)
        .always_on_top(true)
        .fullscreen(true)
        .focused(false)
        .visible(false)
        .skip_taskbar(true)
        .build();
    let Ok(window) = window else {
        engine.dismiss_view(&id);
        return;
    };
    let mut shown = false;
    while let Some(active) = engine.viewer_active(&id) {
        if app.get_webview_window(&label).is_none() { break; }
        if active && !shown {
            if window.show().is_err() || !window.is_visible().unwrap_or(false) || !engine.window_ready(&id) {
                break;
            }
            shown = true;
        }
        if shown && !window.is_visible().unwrap_or(false) { break; }
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    engine.dismiss_view(&id);
    engine.emit_snapshot().await;
    if app.get_webview_window(&label).is_some() && window.destroy().is_err() {
        tracing::warn!("无屏窗口关闭失败");
        if window.hide().is_err() { tracing::warn!("无屏窗口隐藏失败"); }
    }
}
