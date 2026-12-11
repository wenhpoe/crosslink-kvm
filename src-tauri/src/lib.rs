use crosslink_engine::config::{AppConfig, GridPos, PeerProfile};
use crosslink_engine::state::{EngineEvent, EngineSnapshot, OverlayEffectEvent, UiActionEvent};
use crosslink_engine::KvmEngine;
use crosslink_protocol::{DeviceRole, InputEvent, StreamQuality};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::window::Color;
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, State, WebviewUrl,
    WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_opener::OpenerExt;

struct AppState {
    engine: Arc<KvmEngine>,
}

#[tauri::command]
async fn get_snapshot(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn start_host(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    state.engine.start_host().await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn start_client(
    state: State<'_, AppState>,
    host_addr: String,
    pin: String,
) -> Result<EngineSnapshot, String> {
    state.engine.start_client(host_addr, pin).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn stop_session(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    state.engine.stop().await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn set_paused(state: State<'_, AppState>, paused: bool) -> Result<EngineSnapshot, String> {
    state.engine.set_paused(paused).await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn force_release_focus(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    state.engine.force_release_focus().await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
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
async fn disconnect_peer(
    state: State<'_, AppState>,
    device_id: String,
) -> Result<EngineSnapshot, String> {
    state.engine.disconnect_peer(device_id).await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn update_config(
    state: State<'_, AppState>,
    config: AppConfig,
) -> Result<EngineSnapshot, String> {
    state.engine.update_config(config).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn regenerate_pin(state: State<'_, AppState>) -> Result<String, String> {
    Ok(state.engine.regenerate_pin().await)
}

#[tauri::command]
async fn send_files(
    state: State<'_, AppState>,
    target_device_id: Option<String>,
    paths: Vec<String>,
) -> Result<String, String> {
    state.engine.send_files_to_peer(target_device_id, paths).await
}

#[tauri::command]
async fn open_receive_dir(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let dir = state.engine.snapshot().await.config.receive_dir;
    std::fs::create_dir_all(&dir).map_err(|e| format!("无法创建目录: {e}"))?;
    app.opener()
        .open_path(dir, None::<&str>)
        .map_err(|e| format!("无法打开文件夹: {e}"))
}

#[tauri::command]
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
fn set_window_theme(app: AppHandle, theme: String) {
    if let Some(window) = app.get_webview_window("main") {
        let is_dark = theme == "dark";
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
    }
}

// =========================================================================
// v0.2.0 Breakthrough Commands (Audio, Ergonomics, Lock, WoL, Handoff, Vault, Peek, Sidecar)
// =========================================================================

#[tauri::command]
async fn update_peer_profile(
    state: State<'_, AppState>,
    device_id: String,
    profile: PeerProfile,
) -> Result<EngineSnapshot, String> {
    state.engine.update_peer_profile(device_id, profile).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
fn set_peer_audio_gain(
    state: State<'_, AppState>,
    device_id: String,
    volume: f32,
    muted: bool,
) {
    state
        .engine
        .set_peer_audio_gain_live(&device_id, volume, muted);
}

#[tauri::command]
async fn set_audio_bridge_enabled(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<EngineSnapshot, String> {
    state.engine.set_audio_bridge_enabled(enabled).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn sync_lock_all(state: State<'_, AppState>) -> Result<(), String> {
    state.engine.sync_lock_all().await
}

#[tauri::command]
async fn wake_device(
    state: State<'_, AppState>,
    mac_address: String,
    ip: Option<String>,
) -> Result<EngineSnapshot, String> {
    state.engine.wake_device(mac_address, ip).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn forget_remembered_peer(
    state: State<'_, AppState>,
    device_id: String,
) -> Result<EngineSnapshot, String> {
    state.engine.forget_remembered_peer(device_id).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn trigger_handoff(
    state: State<'_, AppState>,
    target_device_id: Option<String>,
) -> Result<String, String> {
    state.engine.trigger_handoff(target_device_id).await
}

#[tauri::command]
async fn trigger_cursor_sonar(state: State<'_, AppState>) -> Result<(), String> {
    state.engine.trigger_cursor_sonar().await;
    Ok(())
}

#[tauri::command]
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
async fn toggle_vault_pin(
    state: State<'_, AppState>,
    item_id: String,
) -> Result<EngineSnapshot, String> {
    state.engine.toggle_vault_pin(item_id).await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn delete_vault_item(
    state: State<'_, AppState>,
    item_id: String,
) -> Result<EngineSnapshot, String> {
    state.engine.delete_vault_item(item_id).await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn clear_vault_unpinned(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    state.engine.clear_vault_unpinned().await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
fn open_clipboard_vault_popup(app: AppHandle) -> Result<(), String> {
    toggle_vault_window(&app, true)
}

#[tauri::command]
async fn set_live_oled_peek_enabled(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<EngineSnapshot, String> {
    state.engine.set_live_oled_peek_enabled(enabled).await?;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
async fn open_pip_window(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: String,
    device_name: String,
) -> Result<EngineSnapshot, String> {
    state
        .engine
        .set_peer_screen_stream(device_id.clone(), true, StreamQuality::PipLive, Some(0))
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
async fn stop_peer_pip(
    state: State<'_, AppState>,
    device_id: String,
) -> Result<EngineSnapshot, String> {
    let keep_oled = state.engine.snapshot().await.config.live_oled_peek_enabled;
    if keep_oled {
        let _ = state
            .engine
            .set_peer_screen_stream(device_id, true, StreamQuality::OledThumb, Some(0))
            .await;
    } else {
        let _ = state
            .engine
            .set_peer_screen_stream(device_id, false, StreamQuality::OledThumb, Some(0))
            .await;
    }
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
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
async fn stop_sidecar(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    state.engine.stop_sidecar().await;
    Ok(state.engine.snapshot().await)
}

#[tauri::command]
fn open_accessibility_settings() {
    crosslink_input::open_accessibility_settings();
}

#[tauri::command]
async fn repair_macos_accessibility(force_resign: bool) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        crosslink_input::repair_accessibility_permissions(force_resign)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn send_sidecar_input(
    state: State<'_, AppState>,
    monitor_index: u32,
    event: InputEvent,
) -> Result<(), String> {
    state.engine.send_sidecar_input(monitor_index, event).await;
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
        let _ = app.emit_to("main", "crosslink://main-focus", ());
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
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let engine = KvmEngine::new();
    let engine_setup = engine.clone();
    let engine_close = engine.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .manage(AppState { engine })
        .setup(move |app| {
            let eng_bg = engine_setup.clone();
            let app_handle = app.handle().clone();

            // Build native System Tray with v0.2.0 quick actions
            let show_item = MenuItem::with_id(app, "show", "打开 CrossLink 主界面", true, None::<&str>)?;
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

            let tray_menu = Menu::with_items(
                app,
                &[
                    &show_item,
                    &vault_item,
                    &handoff_item,
                    &sonar_item,
                    &lock_item,
                    &sep1,
                    &pause_item,
                    &release_item,
                    &stop_item,
                    &sep2,
                    &quit_item,
                ],
            )?;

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
                    match event.id.as_ref() {
                        "show" => show_main_window(app),
                        "vault" => {
                            let _ = toggle_vault_window(app, false);
                        }
                        "handoff" => {
                            tauri::async_runtime::spawn(async move {
                                let _ = eng.trigger_handoff(None).await;
                            });
                        }
                        "sonar" => {
                            tauri::async_runtime::spawn(async move {
                                eng.trigger_cursor_sonar().await;
                            });
                        }
                        "sync_lock" => {
                            tauri::async_runtime::spawn(async move {
                                let _ = eng.sync_lock_all().await;
                            });
                        }
                        "toggle_pause" => {
                            tauri::async_runtime::spawn(async move {
                                let paused = eng.snapshot().await.paused;
                                eng.set_paused(!paused).await;
                            });
                        }
                        "release_focus" => {
                            tauri::async_runtime::spawn(async move {
                                eng.force_release_focus().await;
                            });
                        }
                        "stop" => {
                            tauri::async_runtime::spawn(async move {
                                eng.stop().await;
                            });
                        }
                        "quit" => {
                            let app_quit = app.clone();
                            tauri::async_runtime::spawn(async move {
                                eng.stop().await;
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
            tracing::info!("CrossLink system tray initialized");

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

            // On macOS, automatically self-heal bundle signature & stale TCC entry once per app version
            // whenever Accessibility permission is missing (e.g. right after an OTA auto-update!).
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
                            let _ = crosslink_input::repair_accessibility_permissions(false);
                        }
                    }
                });
            }

            let overlay_seq = Arc::new(AtomicU64::new(0));
            let drag_badge_pinned = Arc::new(AtomicBool::new(false));
            let drag_cursor_pinned = Arc::new(AtomicBool::new(false));

            // Subscribe to engine events -> route to main, overlay, vault, pip & sidecar windows
            tauri::async_runtime::spawn(async move {
                eng_bg.start_services();
                let mut rx = eng_bg.subscribe();
                loop {
                    match rx.recv().await {
                        Ok(EngineEvent::Snapshot(snap)) => {
                            if let Some(tray) = app_handle.tray_by_id("crosslink-tray") {
                                let _ = tray.set_tooltip(Some(format_tray_tooltip(&snap)));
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
                                let _ = app_handle.emit_to("main", "crosslink://snapshot", &snap);
                            }
                            if vault_vis {
                                let _ = app_handle.emit_to("vault", "crosslink://snapshot", &snap);
                            }
                        }
                        Ok(EngineEvent::TransferProgress(prog)) => {
                            let main_vis = app_handle
                                .get_webview_window("main")
                                .and_then(|w| w.is_visible().ok())
                                .unwrap_or(false);
                            if main_vis {
                                let _ = app_handle.emit_to("main", "crosslink://transfer", prog);
                            }
                        }
                        Ok(EngineEvent::ScreenFrame(frame)) => {
                            // Targeted video frame routing: never broadcast base64 JPEGs to unrelated windows!
                            match frame.quality {
                                StreamQuality::SidecarHd => {
                                    if app_handle.get_webview_window("sidecar").is_some() {
                                        let _ = app_handle.emit_to(
                                            "sidecar",
                                            "crosslink://screen-frame",
                                            &frame,
                                        );
                                    }
                                }
                                StreamQuality::PipLive => {
                                    if app_handle.get_webview_window("pip").is_some() {
                                        let _ = app_handle.emit_to(
                                            "pip",
                                            "crosslink://screen-frame",
                                            &frame,
                                        );
                                    }
                                    if let Some(main_w) = app_handle.get_webview_window("main") {
                                        if main_w.is_visible().unwrap_or(false) {
                                            let _ = app_handle.emit_to(
                                                "main",
                                                "crosslink://screen-frame",
                                                &frame,
                                            );
                                        }
                                    }
                                }
                                StreamQuality::OledThumb => {
                                    if let Some(main_w) = app_handle.get_webview_window("main") {
                                        if main_w.is_visible().unwrap_or(false) {
                                            let _ = app_handle.emit_to(
                                                "main",
                                                "crosslink://screen-frame",
                                                &frame,
                                            );
                                        }
                                    }
                                }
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
                                _ => {}
                            }
                            if should_show {
                                if let Some(win) = ensure_overlay_window(&app_handle) {
                                    show_overlay_no_activate(&win);
                                }
                            }
                            let _ = app_handle.emit_to("overlay", "crosslink://overlay", effect);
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
                            UiActionEvent::ToggleClipboardVault => {
                                let _ = toggle_vault_window(&app_handle, false);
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
                        },
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });

            Ok(())
        })
        .on_window_event(move |window, event| {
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
                    _ => {}
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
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
            set_peer_audio_gain,
            set_audio_bridge_enabled,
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
            set_live_oled_peek_enabled,
            open_pip_window,
            stop_peer_pip,
            start_sidecar,
            stop_sidecar,
            send_sidecar_input,
            open_accessibility_settings,
            repair_macos_accessibility,
        ])
        .run(tauri::generate_context!())
        .expect("error while running CrossLink KVM application");
}
