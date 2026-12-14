mod audit;
mod desktop;
#[cfg(all(windows, target_arch = "x86_64"))]
mod display_driver;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use crosslink_capture::capture_monitor_at_cursor_png;
use crosslink_engine::config::{AppConfig, GridPos, PeerProfile};
use crosslink_engine::state::{EngineEvent, EngineSnapshot, OverlayEffectEvent, UiActionEvent};
use crosslink_engine::KvmEngine;
use crosslink_input::{edge_entry_coords, get_cursor_position, get_screen_info, is_left_button_down};
use crosslink_protocol::{DeviceRole, Edge, InputEvent, StreamQuality};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::window::Color;
#[cfg(target_os = "macos")]
use tauri::LogicalPosition;
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, State, WebviewUrl,
    WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_opener::OpenerExt;
use uuid::Uuid;

const MAX_OPEN_PINS: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnipPeerTarget {
    device_id: String,
    device_name: String,
    is_host: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnipSessionPayload {
    data_url: String,
    pixel_width: u32,
    pixel_height: u32,
    monitor_x: i32,
    monitor_y: i32,
    monitor_width: i32,
    monitor_height: i32,
    /// Offset in CSS logical pixels between monitor origin and actual `#snip` window inner origin
    /// (keeps Notch macOS screenshots aligned pixel-for-pixel below the menu bar).
    view_offset_x: f64,
    view_offset_y: f64,
    is_macos: bool,
    peers: Vec<SnipPeerTarget>,
}

struct PinRecord {
    pin_id: String,
    window_label: String,
    origin_device_name: String,
    logical_width: u32,
    logical_height: u32,
    scale: f32,
    opacity: f32,
    png_bytes: Vec<u8>,
    data_url: String,
    carry_mode: bool,
    carry_cancel: Arc<AtomicBool>,
    drag_cancel: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PinClientData {
    pin_id: String,
    origin_device_name: String,
    logical_width: u32,
    logical_height: u32,
    scale: f32,
    opacity: f32,
    data_url: String,
    carry_mode: bool,
    peers: Vec<SnipPeerTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PinMenuActionPayload {
    action: String,
    device_id: Option<String>,
}

struct SnipPinStore {
    snip_session: Mutex<Option<SnipSessionPayload>>,
    snip_opening: AtomicBool,
    pins: Mutex<HashMap<String, PinRecord>>,
    pin_order: Mutex<VecDeque<String>>,
    /// Monotonic sequence for globally unique Pin window labels (`pin-<id>-<seq>`) so reusing a
    /// `pin_id` across Host <-> Client roundtrips NEVER collides with an async-closing WebView2!
    next_window_seq: AtomicU64,
    /// Tracks `PinCarryDrop` control events that arrive milliseconds before the Bulk PNG finishes.
    recently_dropped: Mutex<VecDeque<(String, Instant)>>,
    /// Currently dragged floating Pin `(pin_id, window_label)` for instant `PinEdgeProbe` handoff.
    dragging_pin_id: Mutex<Option<(String, String)>>,
    /// Currently carried floating Pin `(pin_id, window_label, started_at)` so a Pin carried onto
    /// Client can be dragged straight back to Host without releasing the mouse button first.
    carrying_pin_id: Mutex<Option<(String, String, Instant)>>,
    /// Keeps the latest native OS popup menu alive (required for async GTK popup menus on Linux).
    active_context_menu: Mutex<Option<Menu<tauri::Wry>>>,
}

impl SnipPinStore {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            snip_session: Mutex::new(None),
            snip_opening: AtomicBool::new(false),
            pins: Mutex::new(HashMap::new()),
            pin_order: Mutex::new(VecDeque::with_capacity(16)),
            next_window_seq: AtomicU64::new(1),
            recently_dropped: Mutex::new(VecDeque::with_capacity(16)),
            dragging_pin_id: Mutex::new(None),
            carrying_pin_id: Mutex::new(None),
            active_context_menu: Mutex::new(None),
        })
    }

    fn alloc_pin_window_label(&self, pin_id: &str) -> String {
        let seq = self.next_window_seq.fetch_add(1, Ordering::Relaxed);
        format!("pin-{pin_id}-{seq}")
    }

    fn label_for_pin(&self, pin_id: &str) -> Option<String> {
        self.pins.lock().get(pin_id).map(|r| r.window_label.clone())
    }

    fn clear_drag_if_matches(&self, pin_id: &str, label: Option<&str>) {
        let mut d = self.dragging_pin_id.lock();
        let should_clear = match (d.as_ref(), label) {
            (Some((pid, lbl)), Some(expected)) => pid == pin_id && lbl == expected,
            (Some((pid, _)), None) => pid == pin_id,
            _ => false,
        };
        if should_clear {
            *d = None;
        }
    }

    fn clear_carry_if_matches(&self, pin_id: &str, label: Option<&str>) {
        let mut c = self.carrying_pin_id.lock();
        let should_clear = match (c.as_ref(), label) {
            (Some((pid, lbl, _)), Some(expected)) => pid == pin_id && lbl == expected,
            (Some((pid, _, _)), None) => pid == pin_id,
            _ => false,
        };
        if should_clear {
            *c = None;
        }
    }

    fn record_carry_dropped(&self, pin_id: &str) {
        let mut q = self.recently_dropped.lock();
        let now = Instant::now();
        while let Some((_, at)) = q.front() {
            if now.duration_since(*at) > Duration::from_secs(6) {
                q.pop_front();
            } else {
                break;
            }
        }
        q.push_back((pin_id.to_string(), now));
        while q.len() > 24 {
            q.pop_front();
        }
    }

    fn consume_carry_dropped(&self, pin_id: &str) -> bool {
        let mut q = self.recently_dropped.lock();
        if let Some(pos) = q.iter().position(|(id, _)| id == pin_id) {
            q.remove(pos);
            true
        } else {
            false
        }
    }
}

struct AppState {
    engine: Arc<KvmEngine>,
    snip_pins: Arc<SnipPinStore>,
}

#[tauri::command]
async fn get_snapshot(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    tracing::trace!(target: "crosslink_count", snapshot = 1u64);
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn start_host(app: AppHandle, state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    state.engine.start_host().await?;
    if state.engine.has_headless_peer() {
        desktop::warm_window(app, state.engine.local_monitor_count());
    }
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn start_client(
    state: State<'_, AppState>,
    host_addr: String,
    pin: String,
) -> Result<EngineSnapshot, String> {
    state.engine.start_client(host_addr, pin).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn stop_session(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    state.engine.stop().await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn set_paused(state: State<'_, AppState>, paused: bool) -> Result<EngineSnapshot, String> {
    state.engine.set_paused(paused).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn force_release_focus(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    state.engine.force_release_focus().await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn set_peer_position(
    state: State<'_, AppState>,
    device_id: String,
    x: i32,
    y: i32,
) -> Result<EngineSnapshot, String> {
    state
        .engine
        .set_peer_position(device_id, GridPos { x, y })
        .await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn disconnect_peer(
    state: State<'_, AppState>,
    device_id: String,
) -> Result<EngineSnapshot, String> {
    state.engine.disconnect_peer(device_id).await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn update_config(
    state: State<'_, AppState>,
    config: AppConfig,
) -> Result<EngineSnapshot, String> {
    state.engine.update_config(config).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn regenerate_pin(state: State<'_, AppState>) -> Result<String, String> {
    Ok(state.engine.regenerate_pin().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn send_files(
    state: State<'_, AppState>,
    target_device_id: Option<String>,
    paths: Vec<String>,
) -> Result<String, String> {
    state.engine.send_files_to_peer(target_device_id, paths).await
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn open_receive_dir(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let dir = state.engine.snapshot().await.config.receive_dir;
    std::fs::create_dir_all(&dir).map_err(|e| format!("无法创建目录: {e}"))?;
    app.opener()
        .open_path(dir, None::<&str>)
        .map_err(|e| format!("无法打开文件夹: {e}"))
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn open_local_path(app: AppHandle, path: String) -> Result<(), String> {
    let p = std::path::PathBuf::from(&path);
    let target = if p.is_dir() {
        p
    } else if let Some(parent) = p.parent() {
        parent.to_path_buf()
    } else {
        p
    };
    app.opener()
        .open_path(target.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| format!("无法打开所在目录: {e}"))
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all)]
fn set_window_theme(app: AppHandle, theme: String) {
    let is_dark = theme == "dark";
    let target = if is_dark {
        tauri::Theme::Dark
    } else {
        tauri::Theme::Light
    };
    if let Some(window) = app.get_webview_window("main") {
        let bg = if is_dark {
            Color(21, 22, 26, 255)
        } else {
            Color(232, 229, 222, 255)
        };
        let _ = window.set_theme(Some(target));
        let _ = window.set_background_color(Some(bg));
    }
    for (label, win) in app.webview_windows() {
        if label.starts_with("pin-") {
            let _ = win.set_theme(Some(target));
        }
    }
}

// =========================================================================
// Device controls, Handoff, clipboard history, picture-in-picture and Sidecar
// =========================================================================

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn update_peer_profile(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: String,
    profile: PeerProfile,
) -> Result<EngineSnapshot, String> {
    state.engine.update_peer_profile(device_id, profile).await?;
    if state.engine.has_headless_peer() {
        desktop::warm_window(app, state.engine.local_monitor_count());
    }
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn sync_lock_all(state: State<'_, AppState>) -> Result<(), String> {
    state.engine.sync_lock_all().await
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn wake_device(
    state: State<'_, AppState>,
    mac_address: String,
    ip: Option<String>,
) -> Result<EngineSnapshot, String> {
    state.engine.wake_device(mac_address, ip).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn forget_remembered_peer(
    state: State<'_, AppState>,
    device_id: String,
) -> Result<EngineSnapshot, String> {
    state.engine.forget_remembered_peer(device_id).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn trigger_handoff(
    state: State<'_, AppState>,
    target_device_id: Option<String>,
) -> Result<String, String> {
    state.engine.trigger_handoff(target_device_id).await
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn trigger_cursor_sonar(state: State<'_, AppState>) -> Result<(), String> {
    state.engine.trigger_cursor_sonar().await;
    Ok(())
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn paste_vault_item(
    app: AppHandle,
    state: State<'_, AppState>,
    item_id: String,
    auto_paste: bool,
) -> Result<(), String> {
    if auto_paste {
        if let Some(vwin) = app.get_webview_window("vault") {
            let _ = vwin.hide();
        }
    }
    state.engine.paste_vault_item(item_id, auto_paste).await
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn toggle_vault_pin(
    state: State<'_, AppState>,
    item_id: String,
) -> Result<EngineSnapshot, String> {
    state.engine.toggle_vault_pin(item_id).await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn delete_vault_item(
    state: State<'_, AppState>,
    item_id: String,
) -> Result<EngineSnapshot, String> {
    state.engine.delete_vault_item(item_id).await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn clear_vault_unpinned(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    state.engine.clear_vault_unpinned().await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn open_clipboard_vault_popup(app: AppHandle) -> Result<(), String> {
    toggle_vault_window(&app, true)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn open_pip_window(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: String,
    device_name: String,
) -> Result<EngineSnapshot, String> {
    state
        .engine
        .set_peer_pip(device_id.clone(), true)
        .await?;

    let url = format!(
        "index.html#pip?deviceId={}&name={}",
        url_encode(&device_id),
        url_encode(&device_name)
    );
    if let Some(existing) = app.get_webview_window("pip") {
        let _ = existing.close();
    }
    let win = WebviewWindowBuilder::new(&app, "pip", WebviewUrl::App(url.into()))
        .title(format!("CrossLink PiP · {device_name}"))
        .inner_size(640.0, 390.0)
        .min_inner_size(360.0, 230.0)
        .always_on_top(true)
        .decorations(true)
        .resizable(true)
        .build()
        .map_err(|e| format!("无法创建画中画窗口: {e}"))?;
    let _ = win.show();
    let _ = win.set_focus();
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn stop_peer_pip(
    state: State<'_, AppState>,
    device_id: String,
) -> Result<EngineSnapshot, String> {
    state.engine.set_peer_pip(device_id, false).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn start_sidecar(
    state: State<'_, AppState>,
    peer_id: String,
    width: u32,
    height: u32,
    fps: u32,
) -> Result<String, String> {
    state.engine.start_sidecar(peer_id, width, height, fps).await
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn stop_sidecar(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    state.engine.stop_sidecar().await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all)]
fn open_accessibility_settings() {
    crosslink_input::open_accessibility_settings();
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn repair_macos_accessibility(force_resign: bool) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        crosslink_input::repair_accessibility_permissions(force_resign)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

static RELAUNCHING_AS_ADMIN: AtomicBool = AtomicBool::new(false);

async fn trigger_relaunch_as_admin(app: AppHandle, engine: Arc<KvmEngine>) -> Result<String, String> {
    if crosslink_input::is_process_elevated() {
        return Ok("当前已以管理员身份运行".into());
    }
    if RELAUNCHING_AS_ADMIN
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("正在等待系统管理员授权确认，请先完成 UAC 弹窗".into());
    }
    let launched = tokio::task::spawn_blocking(crosslink_input::relaunch_as_admin)
        .await
        .map_err(|e| e.to_string())
        .and_then(|res| res.map_err(|e| e.to_string()));
    if let Err(err) = launched {
        RELAUNCHING_AS_ADMIN.store(false, Ordering::Release);
        return Err(err);
    }
    tracing::info!(target: "crosslink_audit", event = "app.relaunch_admin");
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        engine.shutdown().await;
        app.exit(0);
    });
    Ok("正在以管理员身份重启 CrossLink...".into())
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn relaunch_as_admin(
    window: tauri::WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    if window.label() != "main" {
        return Err("只能在本机控制台执行管理员重启".into());
    }
    trigger_relaunch_as_admin(app, state.engine.clone()).await
}

#[tauri::command]
async fn send_sidecar_input(
    state: State<'_, AppState>,
    monitor_index: u32,
    event: InputEvent,
) -> Result<(), String> {
    tracing::trace!(target: "crosslink_count", sidecar_input = 1u64);
    state.engine.send_sidecar_input(monitor_index, event).await;
    Ok(())
}

// =========================================================================
// v0.3.0 Cross-Device Free Snip, Annotations & Floating Sticky Pin Commands
// =========================================================================

fn decode_base64_png(raw: &str) -> Result<Vec<u8>, String> {
    let stripped = raw
        .trim()
        .strip_prefix("data:image/png;base64,")
        .unwrap_or(raw.trim());
    let bytes = BASE64
        .decode(stripped)
        .map_err(|e| format!("PNG 数据解码失败: {e}"))?;
    if bytes.is_empty() || bytes.len() > 16 * 1024 * 1024 {
        return Err("截图体积无效或超过 16MB 限制".into());
    }
    Ok(bytes)
}

async fn list_remote_peer_targets(engine: &Arc<KvmEngine>) -> Vec<SnipPeerTarget> {
    let snap = engine.snapshot().await;
    let local_id = snap.local_device_id;
    let mut out = Vec::new();
    match snap.role {
        DeviceRole::Host => {
            for p in snap.peers {
                out.push(SnipPeerTarget {
                    device_id: p.device_id,
                    device_name: p.device_name,
                    is_host: false,
                });
            }
        }
        DeviceRole::Client => {
            for d in snap.topology_devices {
                if d.device_id != local_id {
                    out.push(SnipPeerTarget {
                        device_id: d.device_id,
                        device_name: d.device_name,
                        is_host: d.is_host,
                    });
                }
            }
            if out.is_empty() {
                if let Some(host_name) = snap.client_connected_host {
                    out.push(SnipPeerTarget {
                        device_id: "host".to_string(),
                        device_name: host_name,
                        is_host: true,
                    });
                }
            }
        }
        DeviceRole::Stopped => {}
    }
    out
}

/// Hide a Pin window immediately and destroy its WebView asynchronously after 45ms so the
/// caller's thread never stalls on WebView2/WKWebView teardown and never deadlocks window rebuilds.
fn hide_and_close_label(app: &AppHandle, label: String) {
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.hide();
        let app_c = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(45)).await;
            if let Some(w) = app_c.get_webview_window(&label) {
                let _ = w.close();
            }
        });
    }
}

fn close_snip_window_inner(app: &AppHandle, store: &Arc<SnipPinStore>) {
    *store.snip_session.lock() = None;
    store.snip_opening.store(false, Ordering::Release);
    if app.emit_to("snip", "crosslink://snip-clear", ()).is_err() {
        tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
    }
    if let Some(win) = app.get_webview_window("snip") {
        let _ = win.hide();
    }
}

async fn open_snip_window_async(
    app: AppHandle,
    engine: Arc<KvmEngine>,
    store: Arc<SnipPinStore>,
) {
    if store.snip_opening.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Some(existing) = app.get_webview_window("snip") {
        if existing.is_visible().unwrap_or(false) {
            let _ = existing.set_focus();
            store.snip_opening.store(false, Ordering::Release);
            return;
        }
    }

    // Perform full-res capture + Base64 encoding completely off the async/UI threads.
    let started = std::time::Instant::now();
    let cap_res = tokio::task::spawn_blocking(|| {
        let cap = capture_monitor_at_cursor_png()?;
        let data_url = format!("data:image/png;base64,{}", BASE64.encode(&cap.png_bytes));
        Ok::<_, crosslink_capture::CaptureError>((cap, data_url))
    })
    .await;

    let (cap, data_url) = match cap_res {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => {
            store.snip_opening.store(false, Ordering::Release);
            tracing::warn!(target: "crosslink_audit", event = "snip.capture_failed", error = %e);
            tracing::warn!("Free snip capture failed: {e}");
            if app.emit_to("main", "crosslink://snip-error", format!("无法截屏：{e}")).is_err() {
                tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
            }
            return;
        }
        Err(e) => {
            store.snip_opening.store(false, Ordering::Release);
            tracing::warn!(target: "crosslink_audit", event = "snip.task_failed", error = %e);
            tracing::warn!("Free snip capture task error: {e}");
            return;
        }
    };

    tracing::info!(target: "crosslink_audit", event = "snip.captured", width = cap.pixel_width,
        height = cap.pixel_height, elapsed_ms = started.elapsed().as_millis() as u64);
    let peers = list_remote_peer_targets(&engine).await;
    let is_macos = cfg!(target_os = "macos");

    #[allow(unused_mut)]
    let mut payload = SnipSessionPayload {
        data_url,
        pixel_width: cap.pixel_width,
        pixel_height: cap.pixel_height,
        monitor_x: cap.monitor_x,
        monitor_y: cap.monitor_y,
        monitor_width: cap.monitor_width,
        monitor_height: cap.monitor_height,
        view_offset_x: 0.0,
        view_offset_y: 0.0,
        is_macos,
        peers,
    };

    *store.snip_session.lock() = Some(payload.clone());

    // Fast path: reuse already-warmed hidden `#snip` window (<30ms open, zero WebView2 boot lag!)
    let win_res = if let Some(existing) = app.get_webview_window("snip") {
        Ok(existing)
    } else {
        WebviewWindowBuilder::new(&app, "snip", WebviewUrl::App("index.html#snip".into()))
            .title("CrossLink 自由截图")
            .decorations(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .shadow(false)
            .resizable(false)
            .visible(false)
            .build()
    };

    match win_res {
        Ok(win) => {
            #[cfg(target_os = "macos")]
            {
                let _ = win.set_visible_on_all_workspaces(true);
                let _ = win.set_position(LogicalPosition::new(
                    cap.monitor_x as f64,
                    cap.monitor_y as f64,
                ));
                let _ = win.set_size(LogicalSize::new(
                    cap.monitor_width as f64,
                    cap.monitor_height as f64,
                ));
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = win.set_position(PhysicalPosition::new(cap.monitor_x, cap.monitor_y));
                let _ = win.set_size(PhysicalSize::new(
                    cap.monitor_width.max(1) as u32,
                    cap.monitor_height.max(1) as u32,
                ));
            }

            // Notify reused `#snip` to load fresh payload BEFORE showing to prevent stale flash.
            if app.emit_to("snip", "crosslink://snip-ready", ()).is_err() {
                tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
            }
            let _ = win.show();
            let _ = win.set_focus();

            // On macOS, AppKit may clamp a non-fullscreen floating window below the Notch menu bar.
            // Measure exact inner offset so SnipWindow renders pixels 1:1 with the desktop underneath!
            #[cfg(target_os = "macos")]
            {
                let sf = win.scale_factor().unwrap_or(1.0).max(0.5);
                if let Ok(inner_pos) = win.inner_position() {
                    let ax = inner_pos.x as f64 / sf;
                    let ay = inner_pos.y as f64 / sf;
                    if (ax - cap.monitor_x as f64).abs() > 0.5
                        || (ay - cap.monitor_y as f64).abs() > 0.5
                    {
                        payload.view_offset_x = ax - cap.monitor_x as f64;
                        payload.view_offset_y = ay - cap.monitor_y as f64;
                        *store.snip_session.lock() = Some(payload);
                        if app.emit_to("snip", "crosslink://snip-ready", ()).is_err() {
                            tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
                        }
                    }
                }
            }
        }
        Err(e) => {
            tracing::warn!(target: "crosslink_audit", event = "snip.open_failed", error = %e);
            tracing::warn!("Failed to create snip overlay window: {e}");
            *store.snip_session.lock() = None;
        }
    }
    store.snip_opening.store(false, Ordering::Release);
}

fn close_pin_inner(app: &AppHandle, store: &Arc<SnipPinStore>, pin_id: &str) {
    let removed = {
        let mut map = store.pins.lock();
        let rec = map.remove(pin_id);
        let mut order = store.pin_order.lock();
        if let Some(pos) = order.iter().position(|id| id == pin_id) {
            order.remove(pos);
        }
        rec
    };
    store.clear_drag_if_matches(pin_id, None);
    store.clear_carry_if_matches(pin_id, None);
    if let Some(rec) = removed {
        rec.carry_cancel.store(true, Ordering::SeqCst);
        rec.drag_cancel.store(true, Ordering::SeqCst);
        hide_and_close_label(app, rec.window_label);
    }
}

fn close_all_pins_inner(app: &AppHandle, store: &Arc<SnipPinStore>) {
    let win_labels: Vec<String> = {
        let mut map = store.pins.lock();
        let mut order = store.pin_order.lock();
        order.clear();
        map.drain()
            .map(|(_, rec)| {
                rec.carry_cancel.store(true, Ordering::SeqCst);
                rec.drag_cancel.store(true, Ordering::SeqCst);
                rec.window_label
            })
            .collect()
    };
    *store.dragging_pin_id.lock() = None;
    *store.carrying_pin_id.lock() = None;
    let mut to_close = Vec::with_capacity(win_labels.len());
    for label in win_labels {
        if let Some(win) = app.get_webview_window(&label) {
            let _ = win.hide();
            to_close.push(label);
        }
    }
    if !to_close.is_empty() {
        let app_c = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(45)).await;
            for label in to_close {
                if let Some(w) = app_c.get_webview_window(&label) {
                    let _ = w.close();
                }
            }
        });
    }
}

fn set_pin_window_pos_native(win: &tauri::WebviewWindow, x: i32, y: i32) {
    #[cfg(windows)]
    {
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
        };
        if let Ok(hwnd) = win.hwnd() {
            unsafe {
                SetWindowPos(
                    hwnd.0 as HWND,
                    null_mut(),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                );
            }
            return;
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = win.set_position(LogicalPosition::new(x as f64, y as f64));
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = win.set_position(PhysicalPosition::new(x, y));
    }
}

fn get_pin_window_size_in_cursor_units(win: &tauri::WebviewWindow) -> (i32, i32) {
    let raw = win
        .outer_size()
        .unwrap_or_else(|_| PhysicalSize::new(320, 240));
    #[cfg(target_os = "macos")]
    {
        let sf = win.scale_factor().unwrap_or(1.0).max(0.5);
        (
            (raw.width as f64 / sf).round() as i32,
            (raw.height as f64 / sf).round() as i32,
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        (raw.width as i32, raw.height as i32)
    }
}

fn detect_pin_connected_edge_cached(
    edges: &[Option<(String, String)>; 4],
    s: &crosslink_protocol::ScreenInfo,
    cx: i32,
    cy: i32,
    margin: i32,
) -> Option<(Edge, f32)> {
    let min_x = s.virtual_x;
    let min_y = s.virtual_y;
    let vw = s.virtual_width.max(1);
    let vh = s.virtual_height.max(1);
    let max_x = min_x + vw - 1;
    let max_y = min_y + vh - 1;
    let dead = 24;

    if edges[0].is_some() && cx <= min_x + margin && cy >= min_y + dead && cy <= max_y - dead {
        return Some((Edge::Left, ((cy - min_y) as f32 / vh as f32).clamp(0.03, 0.97)));
    }
    if edges[1].is_some() && cx >= max_x - margin && cy >= min_y + dead && cy <= max_y - dead {
        return Some((Edge::Right, ((cy - min_y) as f32 / vh as f32).clamp(0.03, 0.97)));
    }
    if edges[2].is_some() && cy <= min_y + margin && cx >= min_x + dead && cx <= max_x - dead {
        return Some((Edge::Top, ((cx - min_x) as f32 / vw as f32).clamp(0.03, 0.97)));
    }
    if edges[3].is_some() && cy >= max_y - margin && cx >= min_x + dead && cx <= max_x - dead {
        return Some((Edge::Bottom, ((cx - min_x) as f32 / vw as f32).clamp(0.03, 0.97)));
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn open_pin_window(
    app: &AppHandle,
    engine: &Arc<KvmEngine>,
    store: &Arc<SnipPinStore>,
    pin_id: String,
    origin_device_name: String,
    logical_width: u32,
    logical_height: u32,
    scale: f32,
    opacity: f32,
    entry_edge: Option<Edge>,
    normalized_pos: f32,
    explicit_pos: Option<(i32, i32)>,
    carry_mode: bool,
    png_bytes: Vec<u8>,
) -> Result<(), String> {
    // Enforce anti-OOM Pin cap (evict oldest Pin cleanly if exceeding MAX_OPEN_PINS).
    let evicted_id = {
        let mut order = store.pin_order.lock();
        if !order.contains(&pin_id) && order.len() >= MAX_OPEN_PINS {
            order.pop_front()
        } else {
            None
        }
    };
    if let Some(old_id) = evicted_id {
        close_pin_inner(app, store, &old_id);
    }

    // Check whether a fast Control `PinCarryDrop` already arrived before the Bulk PNG finished.
    let effective_carry = carry_mode && !store.consume_carry_dropped(&pin_id);

    let clamped_w = logical_width.clamp(48, 3840);
    let clamped_h = logical_height.clamp(48, 2160);
    let clamped_scale = scale.clamp(0.25, 4.0);
    let clamped_opacity = opacity.clamp(0.2, 1.0);
    let data_url = format!("data:image/png;base64,{}", BASE64.encode(&png_bytes));

    let carry_cancel = Arc::new(AtomicBool::new(!effective_carry));
    let drag_cancel = Arc::new(AtomicBool::new(true));
    // Always allocate a globally unique window label (`pin-<id>-<seq>`) so dragging a Pin back
    // and forth across Host <-> Client NEVER calls `build()` on an async-closing WebView2 label!
    let label = store.alloc_pin_window_label(&pin_id);

    let prev_label = {
        let mut map = store.pins.lock();
        let prev = map.insert(
            pin_id.clone(),
            PinRecord {
                pin_id: pin_id.clone(),
                window_label: label.clone(),
                origin_device_name,
                logical_width: clamped_w,
                logical_height: clamped_h,
                scale: clamped_scale,
                opacity: clamped_opacity,
                png_bytes,
                data_url,
                carry_mode: effective_carry,
                carry_cancel: Arc::clone(&carry_cancel),
                drag_cancel: Arc::clone(&drag_cancel),
            },
        );
        let mut order = store.pin_order.lock();
        if !order.contains(&pin_id) {
            order.push_back(pin_id.clone());
        }
        prev.map(|p| {
            p.carry_cancel.store(true, Ordering::SeqCst);
            p.drag_cancel.store(true, Ordering::SeqCst);
            p.window_label
        })
    };
    if let Some(old_lbl) = prev_label {
        hide_and_close_label(app, old_lbl);
    }

    let win_w = ((clamped_w as f64) * (clamped_scale as f64)).clamp(64.0, 2400.0);
    let win_h = ((clamped_h as f64) * (clamped_scale as f64)).clamp(64.0, 1600.0);
    let url = format!("index.html#pin?id={}", url_encode(&pin_id));

    let pin_theme = if engine.saved_theme() == "dark" {
        tauri::Theme::Dark
    } else {
        tauri::Theme::Light
    };

    let win = WebviewWindowBuilder::new(app, &label, WebviewUrl::App(url.into()))
        .title("CrossLink Pin")
        .inner_size(win_w, win_h)
        .decorations(false)
        .transparent(true)
        .background_color(Color(0, 0, 0, 0))
        .theme(Some(pin_theme))
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .shadow(true)
        .focused(!effective_carry)
        .visible(false)
        .build()
        .map_err(|e| format!("无法创建悬浮贴图窗口: {e}"))?;

    // Guard against races where this Pin was closed or superseded while WebView2 was booting.
    let still_owner = store
        .pins
        .lock()
        .get(&pin_id)
        .map(|r| r.window_label == label)
        .unwrap_or(false);
    if !still_owner {
        hide_and_close_label(app, label);
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        let _ = win.set_visible_on_all_workspaces(true);
    }

    let screen = get_screen_info();
    let (cw, ch) = get_pin_window_size_in_cursor_units(&win);
    let min_x = screen.virtual_x;
    let min_y = screen.virtual_y;
    let max_x = (screen.virtual_x + screen.virtual_width - cw).max(min_x);
    let max_y = (screen.virtual_y + screen.virtual_height - ch).max(min_y);

    let (init_x, init_y) = if let Some((px, py)) = explicit_pos {
        (px.clamp(min_x, max_x), py.clamp(min_y, max_y))
    } else if effective_carry {
        let (cx, cy) = get_cursor_position();
        ((cx - cw / 2).clamp(min_x, max_x), (cy - ch / 2).clamp(min_y, max_y))
    } else if let Some(edge) = entry_edge {
        let (ex, ey) = edge_entry_coords(&screen, edge, normalized_pos);
        let (tx, ty) = match edge {
            Edge::Left => (min_x + 28, ey - ch / 2),
            Edge::Right => (max_x - 28, ey - ch / 2),
            Edge::Top => (ex - cw / 2, min_y + 28),
            Edge::Bottom => (ex - cw / 2, max_y - 28),
        };
        (tx.clamp(min_x, max_x), ty.clamp(min_y, max_y))
    } else {
        // Default 1-click "Pin to Peer": stagger slightly near screen center so multiple pins don't overlap.
        let count = store.pins.lock().len() as i32;
        let offset = ((count - 1).rem_euclid(6)) * 28;
        let cx = min_x + (screen.virtual_width - cw) / 2 + offset;
        let cy = min_y + (screen.virtual_height - ch) / 2 + offset;
        (cx.clamp(min_x, max_x), cy.clamp(min_y, max_y))
    };

    set_pin_window_pos_native(&win, init_x, init_y);
    let _ = win.show();
    if !effective_carry {
        let _ = win.set_focus();
    }

    // Spawn 60Hz carry-mode tracker when a Pin arrives via cross-screen edge drag!
    if effective_carry {
        *store.carrying_pin_id.lock() = Some((pin_id.clone(), label.clone(), Instant::now()));
        let app_c = app.clone();
        let eng_c = Arc::clone(engine);
        let store_c = Arc::clone(store);
        let pid_c = pin_id;
        let label_c = label;
        let cancel_c = carry_cancel;
        let role_at_open = engine.local_role();

        let _ = std::thread::Builder::new()
            .name("crosslink-pin-carry".into())
            .spawn(move || {
                let start = Instant::now();
                let mut saw_local_lbutton = is_left_button_down();
                let mut last_pos = (i32::MIN, i32::MIN);
                let mut left_entry_edge = entry_edge.is_none();
                let cached_screen = get_screen_info();
                let cached_edges = eng_c.connected_neighbor_edges();
                let (ww, wh) = app_c
                    .get_webview_window(&label_c)
                    .map(|w| get_pin_window_size_in_cursor_units(&w))
                    .unwrap_or((cw, ch));

                while !cancel_c.load(Ordering::Acquire) {
                    if start.elapsed() > Duration::from_secs(15) {
                        break;
                    }
                    let Some(w) = app_c.get_webview_window(&label_c) else {
                        store_c.clear_carry_if_matches(&pid_c, Some(&label_c));
                        return;
                    };
                    let (cx, cy) = get_cursor_position();
                    let nx = cx - ww / 2;
                    let ny = cy - wh / 2;
                    if (nx, ny) != last_pos {
                        last_pos = (nx, ny);
                        set_pin_window_pos_native(&w, nx, ny);
                    }

                    // Once the user moves >50px away from the entry edge, allow dragging the
                    // carried Pin straight back across that same edge without releasing LButton!
                    if !left_entry_edge {
                        if let Some(edge) = entry_edge {
                            let far_enough = match edge {
                                Edge::Left => cx >= cached_screen.virtual_x + 50,
                                Edge::Right => {
                                    cx <= cached_screen.virtual_x + cached_screen.virtual_width - 51
                                }
                                Edge::Top => cy >= cached_screen.virtual_y + 50,
                                Edge::Bottom => {
                                    cy <= cached_screen.virtual_y + cached_screen.virtual_height - 51
                                }
                            };
                            if far_enough {
                                left_entry_edge = true;
                            }
                        }
                    }

                    // On Host (or Standalone), monitor the physical OS left mouse button:
                    // - If held while crossing back from Client -> keep gliding until released!
                    // - If never held during the first 120ms (e.g. flung from Client's own trackpad) ->
                    //   anchor cleanly inside the entry edge so it doesn't follow Host's cursor unexpectedly!
                    if role_at_open != DeviceRole::Client {
                        let down = is_left_button_down();
                        if down {
                            saw_local_lbutton = true;
                        } else if saw_local_lbutton {
                            break;
                        } else if start.elapsed() >= Duration::from_millis(120) {
                            if let Some(edge) = entry_edge {
                                let mx = (cached_screen.virtual_x + cached_screen.virtual_width - ww)
                                    .max(cached_screen.virtual_x);
                                let my = (cached_screen.virtual_y + cached_screen.virtual_height - wh)
                                    .max(cached_screen.virtual_y);
                                let (ex, ey) = edge_entry_coords(&cached_screen, edge, normalized_pos);
                                let (ax, ay) = match edge {
                                    Edge::Left => (cached_screen.virtual_x + 28, ey - wh / 2),
                                    Edge::Right => (mx - 28, ey - wh / 2),
                                    Edge::Top => (ex - ww / 2, cached_screen.virtual_y + 28),
                                    Edge::Bottom => (ex - ww / 2, my - 28),
                                };
                                set_pin_window_pos_native(
                                    &w,
                                    ax.clamp(cached_screen.virtual_x, mx),
                                    ay.clamp(cached_screen.virtual_y, my),
                                );
                            }
                            break;
                        }
                    }

                    // Allow continuous back-and-forth or 3rd-monitor chaining after 320ms cooldown.
                    if start.elapsed() > Duration::from_millis(320) {
                        let margin = if eng_c.local_role() == DeviceRole::Client { 3 } else { 1 };
                        if let Some((hit_edge, hit_norm)) = detect_pin_connected_edge_cached(
                            &cached_edges,
                            &cached_screen,
                            cx,
                            cy,
                            margin,
                        ) {
                            if Some(hit_edge) != entry_edge || left_entry_edge {
                                if trigger_pin_edge_handoff(
                                    &app_c,
                                    &eng_c,
                                    &store_c,
                                    &pid_c,
                                    hit_edge,
                                    hit_norm,
                                ) {
                                    return;
                                }
                            }
                        }
                    }

                    std::thread::sleep(Duration::from_millis(16));
                }

                store_c.clear_carry_if_matches(&pid_c, Some(&label_c));
                if let Some(rec) = store_c.pins.lock().get_mut(&pid_c) {
                    if rec.window_label == label_c {
                        rec.carry_mode = false;
                    }
                }
                if app_c.emit_to(&label_c, "crosslink://pin-anchored", ()).is_err() {
                    tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
                }
            });
    }

    Ok(())
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn trigger_snip(state: State<'_, AppState>) -> Result<(), String> {
    state.engine.trigger_snip().await;
    Ok(())
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn get_snip_session(state: State<'_, AppState>) -> Result<Option<SnipSessionPayload>, String> {
    Ok(state.snip_pins.snip_session.lock().clone())
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn close_snip_window(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    close_snip_window_inner(&app, &state.snip_pins);
    Ok(())
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn finish_snip_copy(
    app: AppHandle,
    state: State<'_, AppState>,
    png_base64: String,
    width: u32,
    height: u32,
) -> Result<(), String> {
    let png_bytes = decode_base64_png(&png_base64)?;
    close_snip_window_inner(&app, &state.snip_pins);
    state
        .engine
        .write_png_to_clipboard(png_bytes, width, height)
        .await
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn finish_snip_save(
    app: AppHandle,
    state: State<'_, AppState>,
    png_base64: String,
    save_path: Option<String>,
) -> Result<String, String> {
    let png_bytes = decode_base64_png(&png_base64)?;
    close_snip_window_inner(&app, &state.snip_pins);

    let dest = if let Some(p) = save_path.filter(|s| !s.trim().is_empty()) {
        std::path::PathBuf::from(p)
    } else {
        let dir = state.engine.receive_dir().join("Screenshots");
        std::fs::create_dir_all(&dir).map_err(|e| format!("无法创建截图保存目录: {e}"))?;
        let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
        dir.join(format!("CrossLink_Snip_{ts}.png"))
    };
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    tokio::fs::write(&dest, &png_bytes)
        .await
        .map_err(|e| format!("保存截图文件失败: {e}"))?;
    Ok(dest.to_string_lossy().to_string())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
#[tracing::instrument(target = "command", skip_all, err)]
async fn create_pin_local(
    app: AppHandle,
    state: State<'_, AppState>,
    png_base64: String,
    logical_width: u32,
    logical_height: u32,
    screen_x: Option<i32>,
    screen_y: Option<i32>,
) -> Result<String, String> {
    // Decode PNG off the main thread; capture `#snip` monitor DPI before hiding it.
    let png_bytes = tokio::task::spawn_blocking(move || decode_base64_png(&png_base64))
        .await
        .map_err(|e| format!("PNG 解码任务异常: {e}"))??;
    let snip_meta = state.snip_pins.snip_session.lock().clone();
    #[cfg(not(target_os = "macos"))]
    let snip_sf = app
        .get_webview_window("snip")
        .or_else(|| app.get_webview_window("main"))
        .and_then(|w| w.scale_factor().ok())
        .unwrap_or(1.0)
        .max(0.5);

    close_snip_window_inner(&app, &state.snip_pins);

    // Map CSS logical selection coordinates inside `#snip` back to native screen coordinates
    // so the floating Pin pops into place at the exact spot the user snipped!
    let explicit_pos = match (screen_x, screen_y, snip_meta) {
        (Some(sx), Some(sy), Some(meta)) => {
            #[cfg(target_os = "macos")]
            {
                Some((
                    meta.monitor_x + (meta.view_offset_x.round() as i32) + sx,
                    meta.monitor_y + (meta.view_offset_y.round() as i32) + sy,
                ))
            }
            #[cfg(not(target_os = "macos"))]
            {
                Some((
                    meta.monitor_x + ((sx as f64) * snip_sf).round() as i32,
                    meta.monitor_y + ((sy as f64) * snip_sf).round() as i32,
                ))
            }
        }
        _ => None,
    };

    let pin_id = Uuid::new_v4().simple().to_string()[..10].to_string();
    tracing::debug!(target: "crosslink_audit", event = "pin.created", pin_ref = crosslink_engine::audit::id(&pin_id));
    let origin = state.engine.local_device_name();
    // Running inside `async fn` (Tokio worker thread, never main thread) guarantees zero WebView2 STA deadlock!
    open_pin_window(
        &app,
        &state.engine,
        &state.snip_pins,
        pin_id.clone(),
        origin,
        logical_width,
        logical_height,
        1.0,
        1.0,
        None,
        0.5,
        explicit_pos,
        false,
        png_bytes,
    )?;
    Ok(pin_id)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn create_pin_remote(
    app: AppHandle,
    state: State<'_, AppState>,
    target_device_id: Option<String>,
    png_base64: String,
    logical_width: u32,
    logical_height: u32,
) -> Result<String, String> {
    let png_bytes = decode_base64_png(&png_base64)?;
    close_snip_window_inner(&app, &state.snip_pins);
    let pin_id = Uuid::new_v4().simple().to_string()[..10].to_string();
    tracing::debug!(target: "crosslink_audit", event = "pin.created", pin_ref = crosslink_engine::audit::id(&pin_id));
    state
        .engine
        .send_pin_to_peer(
            target_device_id,
            pin_id,
            logical_width,
            logical_height,
            1.0,
            1.0,
            png_bytes,
        )
        .await
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn get_pin_data(
    state: State<'_, AppState>,
    pin_id: String,
) -> Result<PinClientData, String> {
    let peers = list_remote_peer_targets(&state.engine).await;
    let map = state.snip_pins.pins.lock();
    let rec = map
        .get(&pin_id)
        .ok_or_else(|| "贴图不存在或已关闭".to_string())?;
    Ok(PinClientData {
        pin_id: rec.pin_id.clone(),
        origin_device_name: rec.origin_device_name.clone(),
        logical_width: rec.logical_width,
        logical_height: rec.logical_height,
        scale: rec.scale,
        opacity: rec.opacity,
        data_url: rec.data_url.clone(),
        carry_mode: rec.carry_mode,
        peers,
    })
}

fn trigger_pin_edge_handoff(
    app: &AppHandle,
    engine: &Arc<KvmEngine>,
    store: &Arc<SnipPinStore>,
    pin_id: &str,
    edge: Edge,
    norm_pos: f32,
) -> bool {
    // Atomically REMOVE `pin_id` inside the lock so concurrent callers (8ms drag thread +
    // Host `PinEdgeProbe` + 60Hz carry thread) can NEVER race and send duplicate `PinImage`s!
    let removed = {
        let mut map = store.pins.lock();
        let rec = map.remove(pin_id);
        if rec.is_some() {
            let mut order = store.pin_order.lock();
            if let Some(pos) = order.iter().position(|id| id == pin_id) {
                order.remove(pos);
            }
        }
        rec
    };
    let Some(rec) = removed else {
        return false;
    };
    rec.drag_cancel.store(true, Ordering::SeqCst);
    rec.carry_cancel.store(true, Ordering::SeqCst);
    store.clear_drag_if_matches(pin_id, None);
    store.clear_carry_if_matches(pin_id, None);
    engine.set_client_file_drag_suppressed(false);
    hide_and_close_label(app, rec.window_label);

    let origin_name = rec.origin_device_name;
    let lw = rec.logical_width;
    let lh = rec.logical_height;
    let sc = rec.scale;
    let op = rec.opacity;
    let png = rec.png_bytes;

    let eng_ho = Arc::clone(engine);
    let app_ho = app.clone();
    let store_ho = Arc::clone(store);
    let pid_ho = pin_id.to_string();
    tauri::async_runtime::spawn(async move {
        if let Err(err) = eng_ho
            .handoff_pin_across_edge(
                pid_ho.clone(),
                edge,
                norm_pos,
                lw,
                lh,
                sc,
                op,
                png.clone(),
            )
            .await
        {
            tracing::warn!(target: "crosslink_audit", event = "pin.handoff_failed", error = %err);
            tracing::warn!("Cross-device Pin handoff failed: {err}");
            // Safe fallback on blocking pool so we never stall Tokio workers or lose the Pin!
            let _ = tokio::task::spawn_blocking(move || {
                let _ = open_pin_window(
                    &app_ho,
                    &eng_ho,
                    &store_ho,
                    pid_ho,
                    origin_name,
                    lw,
                    lh,
                    sc,
                    op,
                    None,
                    0.5,
                    None,
                    false,
                    png,
                );
            })
            .await;
        }
    });
    true
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn begin_pin_drag(
    app: AppHandle,
    state: State<'_, AppState>,
    pin_id: String,
    offset_norm_x: f32,
    offset_norm_y: f32,
    scale: f32,
    opacity: f32,
) -> Result<(), String> {
    let (drag_cancel, label) = {
        let mut map = state.snip_pins.pins.lock();
        let rec = map
            .get_mut(&pin_id)
            .ok_or_else(|| "贴图不存在".to_string())?;
        rec.scale = scale.clamp(0.25, 4.0);
        rec.opacity = opacity.clamp(0.2, 1.0);
        rec.carry_mode = false;
        rec.carry_cancel.store(true, Ordering::SeqCst);
        rec.drag_cancel.store(true, Ordering::SeqCst);
        let fresh = Arc::new(AtomicBool::new(false));
        rec.drag_cancel = Arc::clone(&fresh);
        (fresh, rec.window_label.clone())
    };

    state.snip_pins.clear_carry_if_matches(&pin_id, None);
    *state.snip_pins.dragging_pin_id.lock() = Some((pin_id.clone(), label.clone()));
    state.engine.set_client_file_drag_suppressed(true);

    let (ww, wh) = app
        .get_webview_window(&label)
        .map(|w| get_pin_window_size_in_cursor_units(&w))
        .unwrap_or((320, 240));
    let cached_screen = get_screen_info();
    let cached_edges = state.engine.connected_neighbor_edges();
    let margin = if state.engine.local_role() == DeviceRole::Client { 4 } else { 2 };

    let app_d = app.clone();
    let eng_d = Arc::clone(&state.engine);
    let store_d = Arc::clone(&state.snip_pins);
    let off_x = offset_norm_x.clamp(0.05, 0.95);
    let off_y = offset_norm_y.clamp(0.05, 0.95);
    let off_px_x = ((ww as f32) * off_x).round() as i32;
    let off_px_y = ((wh as f32) * off_y).round() as i32;
    let poll_ms: u64 = if cfg!(target_os = "macos") { 14 } else { 8 };

    std::thread::Builder::new()
        .name("crosslink-pin-drag".into())
        .spawn(move || {
            let start = Instant::now();
            let mut last_pos = (i32::MIN, i32::MIN);

            while !drag_cancel.load(Ordering::Acquire) {
                // Allow a brief 50ms grace period after pointerdown before polling OS button release.
                if start.elapsed() > Duration::from_millis(50) && !is_left_button_down() {
                    break;
                }
                let Some(win) = app_d.get_webview_window(&label) else {
                    break;
                };
                let (cx, cy) = get_cursor_position();
                let nx = cx - off_px_x;
                let ny = cy - off_px_y;
                if (nx, ny) != last_pos {
                    last_pos = (nx, ny);
                    set_pin_window_pos_native(&win, nx, ny);
                }

                // Detect connected screen edge hit using pre-cached screen/edge geometry (0 OS enumerations/tick!).
                if let Some((edge, norm_pos)) =
                    detect_pin_connected_edge_cached(&cached_edges, &cached_screen, cx, cy, margin)
                {
                    if trigger_pin_edge_handoff(&app_d, &eng_d, &store_d, &pin_id, edge, norm_pos) {
                        return;
                    }
                }

                std::thread::sleep(Duration::from_millis(poll_ms));
            }

            store_d.clear_drag_if_matches(&pin_id, Some(&label));
            eng_d.set_client_file_drag_suppressed(false);
        })
        .map_err(|e| format!("无法启动贴图拖动线程: {e}"))?;

    Ok(())
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn end_pin_drag(state: State<'_, AppState>, pin_id: String) -> Result<(), String> {
    if let Some(rec) = state.snip_pins.pins.lock().get(&pin_id) {
        rec.drag_cancel.store(true, Ordering::SeqCst);
    }
    state.snip_pins.clear_drag_if_matches(&pin_id, None);
    state.engine.set_client_file_drag_suppressed(false);
    Ok(())
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn anchor_pin_carry(
    app: AppHandle,
    state: State<'_, AppState>,
    pin_id: String,
) -> Result<(), String> {
    let label = {
        let mut map = state.snip_pins.pins.lock();
        map.get_mut(&pin_id).map(|rec| {
            rec.carry_mode = false;
            rec.carry_cancel.store(true, Ordering::SeqCst);
            rec.window_label.clone()
        })
    };
    state.snip_pins.clear_carry_if_matches(&pin_id, None);
    if let Some(lbl) = label {
        if app.emit_to(&lbl, "crosslink://pin-anchored", ()).is_err() {
            tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
        }
    }
    Ok(())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
#[tracing::instrument(target = "command", skip_all, err)]
async fn update_pin_transform(
    app: AppHandle,
    state: State<'_, AppState>,
    pin_id: String,
    scale: f32,
    opacity: f32,
    logical_width: Option<u32>,
    logical_height: Option<u32>,
    png_base64: Option<String>,
) -> Result<(), String> {
    let clamped_scale = scale.clamp(0.25, 4.0);
    let clamped_opacity = opacity.clamp(0.2, 1.0);
    tracing::debug!(target: "crosslink_audit", event = "pin.transform", pin_ref = crosslink_engine::audit::id(&pin_id),
        scale = clamped_scale, opacity = clamped_opacity, image_changed = png_base64.is_some());
    let new_png = match png_base64 {
        Some(raw) => Some(decode_base64_png(&raw)?),
        None => None,
    };

    let (target_w, target_h, label) = {
        let mut map = state.snip_pins.pins.lock();
        let rec = map
            .get_mut(&pin_id)
            .ok_or_else(|| "贴图不存在".to_string())?;
        rec.scale = clamped_scale;
        rec.opacity = clamped_opacity;
        if let Some(w) = logical_width {
            rec.logical_width = w.clamp(48, 3840);
        }
        if let Some(h) = logical_height {
            rec.logical_height = h.clamp(48, 2160);
        }
        if let Some(bytes) = new_png {
            rec.data_url = format!("data:image/png;base64,{}", BASE64.encode(&bytes));
            rec.png_bytes = bytes;
        }
        (
            ((rec.logical_width as f64) * (rec.scale as f64)).clamp(64.0, 2400.0),
            ((rec.logical_height as f64) * (rec.scale as f64)).clamp(64.0, 1600.0),
            rec.window_label.clone(),
        )
    };

    if let Some(win) = app.get_webview_window(&label) {
        // Resize around window center so scroll-wheel zooming feels natural & rock-steady!
        let old_pos = win.outer_position().ok();
        let old_size = win.outer_size().ok();
        let sf = win.scale_factor().unwrap_or(1.0).max(0.5);
        let _ = win.set_size(LogicalSize::new(target_w, target_h));
        if let (Some(op), Some(os)) = (old_pos, old_size) {
            let new_phys_w = (target_w * sf).round() as i32;
            let new_phys_h = (target_h * sf).round() as i32;
            let dx = (os.width as i32 - new_phys_w) / 2;
            let dy = (os.height as i32 - new_phys_h) / 2;
            let _ = win.set_position(PhysicalPosition::new(op.x + dx, op.y + dy));
        }
    }
    Ok(())
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn beam_pin_to_peer(
    app: AppHandle,
    state: State<'_, AppState>,
    pin_id: String,
    target_device_id: Option<String>,
    close_local: bool,
) -> Result<String, String> {
    let (lw, lh, sc, op, png) = {
        let map = state.snip_pins.pins.lock();
        let rec = map
            .get(&pin_id)
            .ok_or_else(|| "贴图不存在".to_string())?;
        (
            rec.logical_width,
            rec.logical_height,
            rec.scale,
            rec.opacity,
            rec.png_bytes.clone(),
        )
    };
    let send_id = if close_local {
        pin_id.clone()
    } else {
        Uuid::new_v4().simple().to_string()[..10].to_string()
    };
    let peer_name = state
        .engine
        .send_pin_to_peer(target_device_id, send_id, lw, lh, sc, op, png)
        .await?;
    if close_local {
        close_pin_inner(&app, &state.snip_pins, &pin_id);
    }
    Ok(peer_name)
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn copy_pin_to_clipboard(
    state: State<'_, AppState>,
    pin_id: String,
) -> Result<(), String> {
    let (png, w, h) = {
        let map = state.snip_pins.pins.lock();
        let rec = map
            .get(&pin_id)
            .ok_or_else(|| "贴图不存在".to_string())?;
        (rec.png_bytes.clone(), rec.logical_width, rec.logical_height)
    };
    state.engine.write_png_to_clipboard(png, w, h).await
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn save_pin_to_disk(
    state: State<'_, AppState>,
    pin_id: String,
    save_path: Option<String>,
) -> Result<String, String> {
    let png = {
        let map = state.snip_pins.pins.lock();
        let rec = map
            .get(&pin_id)
            .ok_or_else(|| "贴图不存在".to_string())?;
        rec.png_bytes.clone()
    };
    let dest = if let Some(p) = save_path.filter(|s| !s.trim().is_empty()) {
        std::path::PathBuf::from(p)
    } else {
        let dir = state.engine.receive_dir().join("Screenshots");
        std::fs::create_dir_all(&dir).map_err(|e| format!("无法创建截图保存目录: {e}"))?;
        let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
        dir.join(format!("CrossLink_Pin_{ts}.png"))
    };
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    tokio::fs::write(&dest, &png)
        .await
        .map_err(|e| format!("保存贴图失败: {e}"))?;
    Ok(dest.to_string_lossy().to_string())
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn close_pin(app: AppHandle, state: State<'_, AppState>, pin_id: String) -> Result<(), String> {
    close_pin_inner(&app, &state.snip_pins, &pin_id);
    Ok(())
}

#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn close_all_pins(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    close_all_pins_inner(&app, &state.snip_pins);
    Ok(())
}

/// Show a true OS-native floating context menu outside the Pin window bounds so even tiny/thin
/// screenshot Pins display 100% of menu items without viewport clipping on Windows/macOS/Linux.
#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn show_pin_context_menu(
    app: AppHandle,
    state: State<'_, AppState>,
    pin_id: String,
) -> Result<(), String> {
    let Some(label) = state.snip_pins.label_for_pin(&pin_id) else {
        return Ok(());
    };
    let Some(win) = app.get_webview_window(&label) else {
        return Ok(());
    };
    let peers = list_remote_peer_targets(&state.engine).await;

    let menu = Menu::new(&app).map_err(|e| format!("无法创建右键菜单: {e}"))?;
    let copy_item = MenuItem::with_id(
        &app,
        format!("pinctx::{pin_id}::copy"),
        "复制图片",
        true,
        Some("CmdOrCtrl+C"),
    )
    .map_err(|e| e.to_string())?;
    let save_item = MenuItem::with_id(
        &app,
        format!("pinctx::{pin_id}::save"),
        "另存为 PNG...",
        true,
        Some("CmdOrCtrl+S"),
    )
    .map_err(|e| e.to_string())?;
    let rotate_item = MenuItem::with_id(
        &app,
        format!("pinctx::{pin_id}::rotate"),
        "顺时针旋转 90°",
        true,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let reset_item = MenuItem::with_id(
        &app,
        format!("pinctx::{pin_id}::reset"),
        "还原 100% 尺寸与不透明",
        true,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;

    menu.append(&copy_item).map_err(|e| e.to_string())?;
    menu.append(&save_item).map_err(|e| e.to_string())?;
    menu.append(&rotate_item).map_err(|e| e.to_string())?;
    menu.append(&reset_item).map_err(|e| e.to_string())?;

    if !peers.is_empty() {
        let sep_peers = PredefinedMenuItem::separator(&app).map_err(|e| e.to_string())?;
        menu.append(&sep_peers).map_err(|e| e.to_string())?;
        for peer in &peers {
            let move_item = MenuItem::with_id(
                &app,
                format!("pinctx::{pin_id}::move::{}", peer.device_id),
                format!("移至 {}", peer.device_name),
                true,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            let mirror_item = MenuItem::with_id(
                &app,
                format!("pinctx::{pin_id}::mirror::{}", peer.device_id),
                format!("镜像复制到 {}", peer.device_name),
                true,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            menu.append(&move_item).map_err(|e| e.to_string())?;
            menu.append(&mirror_item).map_err(|e| e.to_string())?;
        }
    }

    let sep_close = PredefinedMenuItem::separator(&app).map_err(|e| e.to_string())?;
    let close_item = MenuItem::with_id(
        &app,
        format!("pinctx::{pin_id}::close"),
        "关闭此贴图",
        true,
        Some("Escape"),
    )
    .map_err(|e| e.to_string())?;
    let close_all_item = MenuItem::with_id(
        &app,
        format!("pinctx::{pin_id}::close_all"),
        "关闭全部贴图",
        true,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;

    menu.append(&sep_close).map_err(|e| e.to_string())?;
    menu.append(&close_item).map_err(|e| e.to_string())?;
    menu.append(&close_all_item).map_err(|e| e.to_string())?;

    *state.snip_pins.active_context_menu.lock() = Some(menu.clone());
    win.popup_menu(&menu)
        .map_err(|e| format!("无法弹出右键菜单: {e}"))?;
    Ok(())
}

/// Show an OS-native peer picker popup menu when clicking the Pin hover bar Send button with 2+ peers.
#[tauri::command]
#[tracing::instrument(target = "command", skip_all, err)]
async fn show_pin_peer_menu(
    app: AppHandle,
    state: State<'_, AppState>,
    pin_id: String,
) -> Result<(), String> {
    let Some(label) = state.snip_pins.label_for_pin(&pin_id) else {
        return Ok(());
    };
    let Some(win) = app.get_webview_window(&label) else {
        return Ok(());
    };
    let peers = list_remote_peer_targets(&state.engine).await;
    if peers.is_empty() {
        return Ok(());
    }

    let menu = Menu::new(&app).map_err(|e| format!("无法创建设备菜单: {e}"))?;
    for (idx, peer) in peers.iter().enumerate() {
        if idx > 0 {
            let sep = PredefinedMenuItem::separator(&app).map_err(|e| e.to_string())?;
            menu.append(&sep).map_err(|e| e.to_string())?;
        }
        let move_item = MenuItem::with_id(
            &app,
            format!("pinctx::{pin_id}::move::{}", peer.device_id),
            format!("移至 {}", peer.device_name),
            true,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        let mirror_item = MenuItem::with_id(
            &app,
            format!("pinctx::{pin_id}::mirror::{}", peer.device_id),
            format!("镜像复制到 {}", peer.device_name),
            true,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        menu.append(&move_item).map_err(|e| e.to_string())?;
        menu.append(&mirror_item).map_err(|e| e.to_string())?;
    }

    *state.snip_pins.active_context_menu.lock() = Some(menu.clone());
    win.popup_menu(&menu)
        .map_err(|e| format!("无法弹出设备菜单: {e}"))?;
    Ok(())
}

// =========================================================================
// Auxiliary Multi-Window Helpers (Overlay HUD, Vault Spotlight, Sidecar)
// =========================================================================

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        if app.emit_to("main", "crosslink://main-focus", ()).is_err() {
            tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
        }
    }
}

fn show_overlay_no_activate(win: &tauri::WebviewWindow) {
    let already_vis = win.is_visible().unwrap_or(false);
    let _ = win.set_ignore_cursor_events(true);
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, HWND_TOPMOST,
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
        };
        if let Ok(hwnd) = win.hwnd() {
            let h = hwnd.0 as HWND;
            unsafe {
                let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
                let desired = ex
                    | (WS_EX_NOACTIVATE as isize)
                    | (WS_EX_TRANSPARENT as isize)
                    | (WS_EX_TOOLWINDOW as isize);
                if desired != ex {
                    SetWindowLongPtrW(h, GWL_EXSTYLE, desired);
                }
                if !already_vis {
                    SetWindowPos(
                        h,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
            }
            return;
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = win.set_visible_on_all_workspaces(true);
    }
    if !already_vis {
        let _ = win.show();
    }
}

fn ensure_overlay_window(app: &AppHandle) -> Option<tauri::WebviewWindow> {
    if let Some(win) = app.get_webview_window("overlay") {
        return Some(win);
    }
    let builder = WebviewWindowBuilder::new(
        app,
        "overlay",
        WebviewUrl::App("index.html#overlay".into()),
    )
    .title("CrossLink Overlay")
    .transparent(true)
    .background_color(Color(0, 0, 0, 0))
    .decorations(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .focused(false)
    .resizable(false)
    .visible(false);

    match builder.build() {
        Ok(win) => {
            if let Ok(Some(mon)) = win.primary_monitor() {
                let pos = mon.position();
                let size = mon.size();
                let _ = win.set_position(PhysicalPosition::new(pos.x, pos.y));
                let _ = win.set_size(PhysicalSize::new(size.width, size.height));
            }
            let _ = win.set_ignore_cursor_events(true);
            #[cfg(windows)]
            {
                use windows_sys::Win32::Foundation::HWND;
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE,
                    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
                };
                if let Ok(hwnd) = win.hwnd() {
                    let h = hwnd.0 as HWND;
                    unsafe {
                        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
                        SetWindowLongPtrW(
                            h,
                            GWL_EXSTYLE,
                            ex | (WS_EX_NOACTIVATE as isize)
                                | (WS_EX_TRANSPARENT as isize)
                                | (WS_EX_TOOLWINDOW as isize),
                        );
                    }
                }
            }
            Some(win)
        }
        Err(e) => {
            tracing::warn!(target: "crosslink_audit", event = "overlay.open_failed", error = %e);
            tracing::warn!("Could not build transparent overlay window: {e}");
            None
        }
    }
}

fn toggle_vault_window(app: &AppHandle, force_show: bool) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("vault") {
        let is_vis = win.is_visible().unwrap_or(false);
        if is_vis && !force_show {
            let _ = win.hide();
        } else {
            let _ = win.center();
            let _ = win.show();
            let _ = win.set_focus();
            let _ = app.emit("crosslink://vault-focus", ());
        }
        return Ok(());
    }
    let win = WebviewWindowBuilder::new(app, "vault", WebviewUrl::App("index.html#vault".into()))
        .title("CrossLink 剪贴板时光机")
        .inner_size(580.0, 520.0)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .background_color(Color(0, 0, 0, 0))
        .always_on_top(true)
        .skip_taskbar(true)
        .center()
        .build()
        .map_err(|e| format!("无法打开剪贴板时光机窗口: {e}"))?;
    let _ = win.show();
    let _ = win.set_focus();
    Ok(())
}

fn open_sidecar_viewer_window(app: &AppHandle, host_name: &str, width: u32, height: u32) {
    let url = format!(
        "index.html#sidecar?hostName={}&w={}&h={}",
        url_encode(host_name),
        width,
        height
    );
    if let Some(existing) = app.get_webview_window("sidecar") {
        let _ = existing.close();
    }
    if let Ok(win) = WebviewWindowBuilder::new(app, "sidecar", WebviewUrl::App(url.into()))
        .title(format!("CrossLink Sidecar · {host_name}"))
        .inner_size(1280.0, 760.0)
        .decorations(false)
        .fullscreen(true)
        .always_on_top(true)
        .build()
    {
        let _ = win.show();
        let _ = win.set_focus();
    }
}

fn close_sidecar_viewer_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("sidecar") {
        let _ = win.close();
    }
}

fn format_tray_tooltip(snap: &EngineSnapshot) -> String {
    if snap.paused {
        return "CrossLink KVM · 已暂停共享".to_string();
    }
    match snap.role {
        DeviceRole::Stopped => "CrossLink KVM · 待机中".to_string(),
        DeviceRole::Host => format!(
            "CrossLink KVM · 主控端 ({} 台已连接) · 焦点: {}",
            snap.peers.len(),
            snap.active_focus_device_name
        ),
        DeviceRole::Client => format!("CrossLink KVM · 被控端 · {}", snap.client_status_message),
    }
}

pub fn run() {
    #[cfg(windows)]
    {
        // When relaunched with UAC elevation (`--wait-pid <old_pid>`), wait for the previous
        // non-elevated instance to finish shutting down before initializing audit markers,
        // WebView2 user-data locks, or TCP/UDP 24800 listeners.
        crosslink_input::wait_for_relaunch_parent_if_requested();
        // Opt out of Windows 11 EcoQoS CPU & timer throttling when minimized, and keep hidden
        // pre-warmed `#desktop` WebView2 decode responsive when `main` is minimized.
        crosslink_input::disable_background_throttling();
        const OCCLUSION_FLAG: &str = "--disable-features=CalculateNativeWinOcclusion";
        let existing = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").unwrap_or_default();
        if !existing.contains("CalculateNativeWinOcclusion") {
            let combined = if existing.trim().is_empty() {
                OCCLUSION_FLAG.to_string()
            } else {
                format!("{existing} {OCCLUSION_FLAG}")
            };
            std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", combined);
        }
    }
    let startup = std::time::Instant::now();
    let mut logger = audit::install();
    let engine = KvmEngine::new();
    engine.migrate_legacy_session(|id, role| logger.as_ref()?.previous_session(id, role));
    let snip_pins = SnipPinStore::new();
    let engine_setup = engine.clone();
    let engine_close = engine.clone();
    let snip_pins_setup = snip_pins.clone();
    let snip_pins_close = snip_pins.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .manage(AppState { engine, snip_pins })
        .setup(move |app| {
            crosslink_input::disable_background_throttling();
            let eng_bg = engine_setup.clone();
            let store_bg = snip_pins_setup.clone();
            let store_menu = snip_pins_setup.clone();
            let app_handle = app.handle().clone();

            // Build native System Tray with v0.2.0 & v0.3.0 quick actions
            let show_item = MenuItem::with_id(app, "show", "打开 CrossLink 主界面", true, None::<&str>)?;
            let snip_item = MenuItem::with_id(app, "snip", "自由截图与贴图 (Ctrl+Alt+A)", true, None::<&str>)?;
            let close_pins_item = MenuItem::with_id(app, "close_all_pins", "关闭全部悬浮贴图", true, None::<&str>)?;
            let vault_item = MenuItem::with_id(app, "vault", "剪贴板时光机 (Ctrl+Alt+V)", true, None::<&str>)?;
            let handoff_item = MenuItem::with_id(app, "handoff", "跨机 Handoff 瞬移 (Ctrl+Alt+B)", true, None::<&str>)?;
            let sonar_item = MenuItem::with_id(app, "sonar", "寻找光标声呐 (Ctrl+Alt+F)", true, None::<&str>)?;
            let lock_item = MenuItem::with_id(app, "sync_lock", "一键联动锁屏 (Ctrl+Alt+L)", true, None::<&str>)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let pause_item = MenuItem::with_id(app, "toggle_pause", "暂停 / 恢复共享", true, None::<&str>)?;
            let release_item = MenuItem::with_id(
                app,
                "release_focus",
                "紧急释放焦点 (Ctrl+Alt+Esc)",
                true,
                None::<&str>,
            )?;
            let stop_item = MenuItem::with_id(app, "stop", "停止当前共享", true, None::<&str>)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let quit_item = MenuItem::with_id(app, "quit", "退出 CrossLink", true, None::<&str>)?;

            let mut tray_items: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> = vec![
                &show_item,
                &snip_item,
                &close_pins_item,
                &vault_item,
                &handoff_item,
                &sonar_item,
                &lock_item,
                &sep1,
                &pause_item,
                &release_item,
                &stop_item,
                &sep2,
            ];
            #[cfg(windows)]
            let relaunch_admin_item = if !crosslink_input::is_process_elevated() {
                Some(MenuItem::with_id(
                    app,
                    "relaunch_admin",
                    "以管理员身份重启",
                    true,
                    None::<&str>,
                )?)
            } else {
                None
            };
            #[cfg(windows)]
            if let Some(ref item) = relaunch_admin_item {
                tray_items.push(item);
            }
            tray_items.push(&quit_item);
            let tray_menu = Menu::with_items(app, &tray_items)?;

            let eng_menu = engine_setup.clone();
            let mut tray_builder = TrayIconBuilder::with_id("crosslink-tray")
                .menu(&tray_menu)
                .tooltip("CrossLink KVM · 待机中")
                .show_menu_on_left_click(false)
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                })
                .on_menu_event(move |app, event| {
                    let eng = eng_menu.clone();
                    let action = match event.id.as_ref() {
                        id @ ("show" | "snip" | "close_all_pins" | "vault" | "handoff" | "sonar" |
                            "sync_lock" | "toggle_pause" | "release_focus" | "stop" | "relaunch_admin" | "quit") => id,
                        _ => "other",
                    };
                    tracing::info!(target: "crosslink_audit", event = "tray.action", action);
                    match event.id.as_ref() {
                        "show" => show_main_window(app),
                        "snip" => {
                            tauri::async_runtime::spawn(async move {
                                eng.trigger_snip().await;
                            });
                        }
                        "close_all_pins" => {
                            close_all_pins_inner(app, &store_menu);
                        }
                        "vault" => {
                            let app_v = app.clone();
                            tauri::async_runtime::spawn(async move {
                                if let Err(error) = toggle_vault_window(&app_v, false) {
                                    tracing::warn!(target: "crosslink_audit", event = "vault.window_failed", error = %error);
                                }
                            });
                        }
                        "handoff" => {
                            tauri::async_runtime::spawn(async move {
                                if let Err(error) = eng.trigger_handoff(None).await {
                                    tracing::warn!(target: "crosslink_audit", event = "handoff.failed", error = %error);
                                }
                            });
                        }
                        "sonar" => {
                            tauri::async_runtime::spawn(async move {
                                eng.trigger_cursor_sonar().await;
                            });
                        }
                        "sync_lock" => {
                            tauri::async_runtime::spawn(async move {
                                if let Err(error) = eng.sync_lock_all().await {
                                    tracing::warn!(target: "crosslink_audit", event = "lock.failed", error = %error);
                                }
                            });
                        }
                        "toggle_pause" => {
                            tauri::async_runtime::spawn(async move {
                                let paused = eng.snapshot().await.paused;
                                if let Err(error) = eng.set_paused(!paused).await {
                                    tracing::warn!(target: "crosslink_audit", event = "session.pause_failed", error = %error);
                                }
                            });
                        }
                        "release_focus" => {
                            tauri::async_runtime::spawn(async move {
                                eng.force_release_focus().await;
                            });
                        }
                        "stop" => {
                            tauri::async_runtime::spawn(async move {
                                if let Err(error) = eng.stop().await {
                                    tracing::warn!(target: "crosslink_audit", event = "session.stop_failed", error = %error);
                                }
                            });
                        }
                        "relaunch_admin" => {
                            let app_admin = app.clone();
                            tauri::async_runtime::spawn(async move {
                                if let Err(error) = trigger_relaunch_as_admin(app_admin, eng).await {
                                    tracing::warn!(target: "crosslink_audit", event = "app.relaunch_admin_failed", error = %error);
                                }
                            });
                        }
                        "quit" => {
                            let app_quit = app.clone();
                            tauri::async_runtime::spawn(async move {
                                eng.shutdown().await;
                                app_quit.exit(0);
                            });
                        }
                        _ => {}
                    }
                });

            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            let _tray = tray_builder.build(app)?;
            tracing::info!(target: "crosslink_audit", event = "tray.ready");
            tracing::info!("CrossLink system tray initialized");

            // Dispatch OS-native Pin context/peer popup menu actions back to the owning Pin window.
            let store_pinctx = Arc::clone(&snip_pins_setup);
            app.on_menu_event(move |app_h, event| {
                let id = event.id.as_ref();
                if let Some(rest) = id.strip_prefix("pinctx::") {
                    let mut parts = rest.splitn(3, "::");
                    let Some(pin_id) = parts.next() else {
                        return;
                    };
                    let Some(action) = parts.next() else {
                        return;
                    };
                    let device_id = parts.next().map(|s| s.to_string());
                    if matches!(action, "close" | "close_all" | "copy" | "save" | "rotate" | "reset" | "move" | "mirror") {
                        tracing::info!(target: "crosslink_audit", event = "pin.menu", action, pin_ref = crosslink_engine::audit::id(pin_id));
                    }
                    match action {
                        "close" => close_pin_inner(app_h, &store_pinctx, pin_id),
                        "close_all" => close_all_pins_inner(app_h, &store_pinctx),
                        "copy" | "save" | "rotate" | "reset" | "move" | "mirror" => {
                            if let Some(label) = store_pinctx.label_for_pin(pin_id) {
                                if app_h.emit_to(
                                    &label,
                                    "crosslink://pin-action",
                                    PinMenuActionPayload {
                                        action: action.to_string(),
                                        device_id,
                                    },
                                ).is_err() {
                                    tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            });

            if let Some(window) = app.get_webview_window("main") {
                let saved_theme = engine_setup.saved_theme();
                let is_dark = saved_theme == "dark";
                let target = if is_dark {
                    tauri::Theme::Dark
                } else {
                    tauri::Theme::Light
                };
                let bg = if is_dark {
                    Color(21, 22, 26, 255)
                } else {
                    Color(232, 229, 222, 255)
                };
                let _ = window.set_theme(Some(target));
                let _ = window.set_background_color(Some(bg));
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }

            // Pre-create hidden click-through Overlay window & Vault Spotlight window so first trigger has 0ms lag.
            let _ = ensure_overlay_window(&app_handle);

            // A transient denial after an update must never rewrite the bundle or reset TCC.
            // Only request the system Accessibility prompt, at most once per version.
            #[cfg(target_os = "macos")]
            {
                let cfg_dir = app.path().app_config_dir().ok();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(900));
                    if !crosslink_input::check_platform_diagnostics().inject_ready {
                        let current_ver = env!("CARGO_PKG_VERSION");
                        let marker = cfg_dir.map(|d| d.join(".tcc_repaired_version"));
                        let already_done = marker
                            .as_ref()
                            .and_then(|p| std::fs::read_to_string(p).ok())
                            .map(|s| s.trim() == current_ver)
                            .unwrap_or(false);
                        if !already_done {
                            if let Some(ref p) = marker {
                                if let Some(parent) = p.parent() {
                                    let _ = std::fs::create_dir_all(parent);
                                }
                                let _ = std::fs::write(p, current_ver);
                            }
                            crosslink_input::prompt_accessibility_permission();
                        }
                    }
                });
            }

            let overlay_seq = Arc::new(AtomicU64::new(0));
            let drag_badge_pinned = Arc::new(AtomicBool::new(false));
            let drag_cursor_pinned = Arc::new(AtomicBool::new(false));

            // Subscribe to engine events -> route to main, overlay, vault, pip & sidecar windows
            tauri::async_runtime::spawn(async move {
                let mut rx = eng_bg.subscribe();
                eng_bg.start_services();
                if eng_bg.has_headless_peer() {
                    let warm_app = app_handle.clone();
                    let warm_count = eng_bg.local_monitor_count();
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(1200)).await;
                        desktop::warm_window(warm_app, warm_count);
                    });
                }
                let mut last_permissions = None;
                loop {
                    match rx.recv().await {
                        Ok(EngineEvent::Snapshot(snap)) => {
                            let permissions = (snap.diagnostics.capture_ready, snap.diagnostics.inject_ready);
                            if last_permissions != Some(permissions) {
                                tracing::info!(target: "crosslink_audit", event = "permissions.state",
                                    capture = permissions.0, inject = permissions.1, warnings = snap.diagnostics.warnings.len());
                                last_permissions = Some(permissions);
                            }
                            if let Some(tray) = app_handle.tray_by_id("crosslink-tray") {
                                let _ = tray.set_tooltip(Some(format_tray_tooltip(&snap)));
                            }
                            if snap.role == DeviceRole::Host && eng_bg.has_headless_peer() {
                                desktop::warm_window(
                                    app_handle.clone(),
                                    eng_bg.local_monitor_count(),
                                );
                            }
                            // Targeted IPC routing: only deliver snapshots to visible UI windows
                            // (never wake hidden overlay / pip / sidecar WebViews with snapshot JSON!).
                            let main_vis = app_handle
                                .get_webview_window("main")
                                .and_then(|w| w.is_visible().ok())
                                .unwrap_or(false);
                            let vault_vis = app_handle
                                .get_webview_window("vault")
                                .and_then(|w| w.is_visible().ok())
                                .unwrap_or(false);
                            if main_vis {
                                if app_handle.emit_to("main", "crosslink://snapshot", &snap).is_err() {
                                    tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
                                }
                            }
                            if vault_vis {
                                if app_handle.emit_to("vault", "crosslink://snapshot", &snap).is_err() {
                                    tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
                                }
                            }
                        }
                        Ok(EngineEvent::TransferProgress(prog)) => {
                            let main_vis = app_handle
                                .get_webview_window("main")
                                .and_then(|w| w.is_visible().ok())
                                .unwrap_or(false);
                            if main_vis {
                                if app_handle.emit_to("main", "crosslink://transfer", prog).is_err() {
                                    tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
                                }
                            }
                        }
                        Ok(EngineEvent::ScreenFrame(frame)) => {
                            tracing::trace!(target: "crosslink_count", frame_received = 1u64);
                            // Targeted video frame routing: never broadcast base64 JPEGs to unrelated windows!
                            match frame.quality {
                                StreamQuality::SidecarHd => {
                                    if app_handle.get_webview_window("sidecar").is_some() {
                                        if app_handle.emit_to(
                                            "sidecar",
                                            "crosslink://screen-frame",
                                            &frame,
                                        ).is_err() {
                                            tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
                                        }
                                    }
                                }
                                StreamQuality::PipLive => {
                                    if app_handle.get_webview_window("pip").is_some() {
                                        if app_handle.emit_to(
                                            "pip",
                                            "crosslink://screen-frame",
                                            &frame,
                                        ).is_err() {
                                            tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
                                        }
                                    }
                                }
                                StreamQuality::Reserved => continue,
                            }
                        }
                        Ok(EngineEvent::OverlayEffect(effect)) => {
                            let mut hide_delay_ms: u64 = 2600;
                            let mut should_show = true;
                            match &effect {
                                OverlayEffectEvent::DragBadge { visible, .. } => {
                                    drag_badge_pinned.store(*visible, Ordering::Release);
                                    if !*visible {
                                        should_show = false;
                                        hide_delay_ms = 420;
                                    }
                                }
                                OverlayEffectEvent::DragCursor { visible, .. } => {
                                    drag_cursor_pinned.store(*visible, Ordering::Release);
                                    if !*visible {
                                        should_show = false;
                                        hide_delay_ms = 420;
                                    }
                                }
                                OverlayEffectEvent::DragDropResult { .. } => {
                                    hide_delay_ms = 4800;
                                }
                                OverlayEffectEvent::HandoffToast { kind, .. }
                                    if kind.contains("UIPI")
                                        || kind.contains("管理员")
                                        || kind.contains("连接中断")
                                        || kind.contains("显示输出")
                                        || kind.contains("工作机授权")
                                        || kind.contains("显示参数") =>
                                {
                                    hide_delay_ms = 5600;
                                }
                                _ => {}
                            }
                            if let OverlayEffectEvent::HandoffToast {
                                from_device,
                                kind,
                                preview,
                            } = &effect
                            {
                                if kind.contains("UIPI")
                                    || kind.contains("管理员")
                                    || kind.contains("连接中断")
                                {
                                    if let Some(viewer_id) = eng_bg.current_viewer_id() {
                                        #[cfg(target_os = "macos")]
                                        let label = format!("desktop-{viewer_id}-0");
                                        #[cfg(not(target_os = "macos"))]
                                        let label = {
                                            let _ = viewer_id;
                                            "desktop".to_string()
                                        };
                                        let notice = serde_json::json!({
                                            "title": format!("{kind} · {from_device}"),
                                            "body": preview,
                                        });
                                        let _ = app_handle.emit_to(
                                            &label,
                                            "crosslink://desktop-notice",
                                            notice,
                                        );
                                    }
                                }
                            }
                            if should_show {
                                if let Some(win) = ensure_overlay_window(&app_handle) {
                                    show_overlay_no_activate(&win);
                                }
                            }
                            if app_handle.emit_to("overlay", "crosslink://overlay", effect).is_err() {
                                tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
                            }
                            let seq = overlay_seq.fetch_add(1, Ordering::AcqRel) + 1;
                            let seq_ref = overlay_seq.clone();
                            let badge_pin_ref = drag_badge_pinned.clone();
                            let cursor_pin_ref = drag_cursor_pinned.clone();
                            let app_hide = app_handle.clone();
                            tauri::async_runtime::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(hide_delay_ms)).await;
                                if seq_ref.load(Ordering::Acquire) == seq
                                    && !badge_pin_ref.load(Ordering::Acquire)
                                    && !cursor_pin_ref.load(Ordering::Acquire)
                                {
                                    if let Some(win) = app_hide.get_webview_window("overlay") {
                                        let _ = win.hide();
                                    }
                                }
                            });
                        }
                        Ok(EngineEvent::UiAction(action)) => match action {
                            UiActionEvent::OpenDesktop { id, monitors } => {
                                tauri::async_runtime::spawn(desktop::present(
                                    app_handle.clone(),
                                    eng_bg.clone(),
                                    id,
                                    monitors,
                                ));
                            }
                            UiActionEvent::ToggleClipboardVault => {
                                if let Err(error) = toggle_vault_window(&app_handle, false) {
                                    tracing::warn!(target: "crosslink_audit", event = "vault.window_failed", error = %error);
                                }
                            }
                            UiActionEvent::OpenSidecar {
                                host_name,
                                width,
                                height,
                            } => {
                                open_sidecar_viewer_window(&app_handle, &host_name, width, height);
                            }
                            UiActionEvent::CloseSidecar => {
                                close_sidecar_viewer_window(&app_handle);
                            }
                            UiActionEvent::OpenSnip => {
                                let app_s = app_handle.clone();
                                let eng_s = eng_bg.clone();
                                let st_s = store_bg.clone();
                                tauri::async_runtime::spawn(async move {
                                    open_snip_window_async(app_s, eng_s, st_s).await;
                                });
                            }
                            UiActionEvent::OpenPin {
                                pin_id,
                                origin_device_name,
                                logical_width,
                                logical_height,
                                scale,
                                opacity,
                                entry_edge,
                                normalized_pos,
                                carry_mode,
                                png_bytes,
                            } => {
                                // Spawn off the EngineEvent broadcast loop on a blocking pool thread
                                // so WebView2/WKWebView boot NEVER stalls overlay/snapshot/probe events!
                                let app_p = app_handle.clone();
                                let eng_p = eng_bg.clone();
                                let st_p = store_bg.clone();
                                tokio::task::spawn_blocking(move || {
                                    if let Err(e) = open_pin_window(
                                        &app_p,
                                        &eng_p,
                                        &st_p,
                                        pin_id,
                                        origin_device_name,
                                        logical_width,
                                        logical_height,
                                        scale,
                                        opacity,
                                        entry_edge,
                                        normalized_pos,
                                        None,
                                        carry_mode,
                                        png_bytes,
                                    ) {
                                        tracing::warn!(target: "crosslink_audit", event = "pin.open_failed", error = %e);
                                        tracing::warn!("open_pin_window failed: {e}");
                                    }
                                });
                            }
                            UiActionEvent::PinCarryDropped { pin_id } => {
                                store_bg.record_carry_dropped(&pin_id);
                                store_bg.clear_carry_if_matches(&pin_id, None);
                                let label = {
                                    let mut map = store_bg.pins.lock();
                                    map.get_mut(&pin_id).map(|rec| {
                                        rec.carry_mode = false;
                                        rec.carry_cancel.store(true, Ordering::SeqCst);
                                        rec.window_label.clone()
                                    })
                                };
                                if let Some(lbl) = label {
                                    if app_handle.emit_to(
                                        &lbl,
                                        "crosslink://pin-anchored",
                                        (),
                                    ).is_err() {
                                        tracing::trace!(target: "crosslink_count", bridge_errors = 1u64);
                                    }
                                }
                            }
                            UiActionEvent::PinEdgeProbe {
                                edge,
                                normalized_pos,
                            } => {
                                let probe_pin_id = store_bg
                                    .dragging_pin_id
                                    .lock()
                                    .as_ref()
                                    .map(|(pid, _)| pid.clone())
                                    .or_else(|| {
                                        store_bg.carrying_pin_id.lock().as_ref().and_then(
                                            |(pid, _, started)| {
                                                if started.elapsed() >= Duration::from_millis(320) {
                                                    Some(pid.clone())
                                                } else {
                                                    None
                                                }
                                            },
                                        )
                                    });
                                if let Some(active_pin_id) = probe_pin_id {
                                    let _ = trigger_pin_edge_handoff(
                                        &app_handle,
                                        &eng_bg,
                                        &store_bg,
                                        &active_pin_id,
                                        edge,
                                        normalized_pos,
                                    );
                                }
                            }
                        },
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                            tracing::warn!(target: "crosslink_audit", event = "ui.lagged", missed);
                            continue;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });

            tracing::info!(target: "crosslink_audit", event = "app.ready", elapsed_ms = startup.elapsed().as_millis() as u64);
            Ok(())
        })
        .on_window_event(move |window, event| {
            let phase = match event {
                WindowEvent::CloseRequested { .. } => Some("close_requested"),
                WindowEvent::Destroyed => Some("destroyed"),
                _ => None,
            };
            if let Some(phase) = phase {
                tracing::debug!(target: "crosslink_audit", event = "window.state", phase,
                    window = audit::window_kind(window.label()));
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                match window.label() {
                    "main" => {
                        if engine_close.minimize_to_tray_on_close() {
                            api.prevent_close();
                            let _ = window.hide();
                        }
                    }
                    "vault" | "overlay" => {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                    "snip" => {
                        api.prevent_close();
                        *snip_pins_close.snip_session.lock() = None;
                        snip_pins_close.snip_opening.store(false, Ordering::Release);
                        let _ = window.hide();
                    }
                    label if label == "desktop" || label.starts_with("desktop-ext-") => {
                        api.prevent_close();
                        let _ = window.hide();
                        engine_close.dismiss_active_view();
                    }
                    label if label.starts_with("pin-") => {
                        // Only remove the Pin record whose active `window_label` matches this
                        // exact closing window (prevents a deferred old window from deleting a
                        // newly reopened Pin with the same `pin_id`!).
                        let matching_pid = {
                            let mut map = snip_pins_close.pins.lock();
                            let found = map
                                .iter()
                                .find(|(_, rec)| rec.window_label == label)
                                .map(|(pid, _)| pid.clone());
                            if let Some(ref pid) = found {
                                if let Some(rec) = map.remove(pid) {
                                    rec.carry_cancel.store(true, Ordering::SeqCst);
                                    rec.drag_cancel.store(true, Ordering::SeqCst);
                                }
                            }
                            found
                        };
                        if let Some(pid) = matching_pid {
                            let mut order = snip_pins_close.pin_order.lock();
                            if let Some(pos) = order.iter().position(|id| id == &pid) {
                                order.remove(pos);
                            }
                            snip_pins_close.clear_drag_if_matches(&pid, Some(label));
                            snip_pins_close.clear_carry_if_matches(&pid, Some(label));
                        }
                    }
                    _ => {}
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            audit::frontend::frontend_event,
            get_snapshot,
            start_host,
            start_client,
            stop_session,
            set_paused,
            force_release_focus,
            set_peer_position,
            disconnect_peer,
            update_config,
            regenerate_pin,
            send_files,
            open_receive_dir,
            open_local_path,
            set_window_theme,
            update_peer_profile,
            desktop::open_display_manager,
            desktop::allow_desktop,
            desktop::set_desktop_auto_allow,
            desktop::desktop_wait_session,
            desktop::desktop_frame,
            desktop::desktop_cursor,
            desktop::desktop_rendered,
            sync_lock_all,
            wake_device,
            forget_remembered_peer,
            trigger_handoff,
            trigger_cursor_sonar,
            paste_vault_item,
            toggle_vault_pin,
            delete_vault_item,
            clear_vault_unpinned,
            open_clipboard_vault_popup,
            open_pip_window,
            stop_peer_pip,
            start_sidecar,
            stop_sidecar,
            send_sidecar_input,
            open_accessibility_settings,
            repair_macos_accessibility,
            relaunch_as_admin,
            trigger_snip,
            get_snip_session,
            close_snip_window,
            finish_snip_copy,
            finish_snip_save,
            create_pin_local,
            create_pin_remote,
            get_pin_data,
            begin_pin_drag,
            end_pin_drag,
            anchor_pin_carry,
            update_pin_transform,
            beam_pin_to_peer,
            copy_pin_to_clipboard,
            save_pin_to_disk,
            close_pin,
            close_all_pins,
            show_pin_context_menu,
            show_pin_peer_menu,
        ])
        .build(tauri::generate_context!())
        .expect("error while building CrossLink KVM application")
        .run(move |_, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(guard) = logger.take() {
                    guard.shutdown();
                }
            }
        });
}
