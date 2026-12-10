use crosslink_engine::config::{AppConfig, GridPos};
use crosslink_engine::state::{EngineEvent, EngineSnapshot};
use crosslink_engine::KvmEngine;
use crosslink_protocol::DeviceRole;
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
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
fn set_window_theme(app: AppHandle, theme: String) {
    if let Some(window) = app.get_webview_window("main") {
        let target = if theme == "dark" {
            tauri::Theme::Dark
        } else {
            tauri::Theme::Light
        };
        let _ = window.set_theme(Some(target));
    }
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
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
            // Start async background services (LAN discovery + clipboard watcher)
            let eng_bg = engine_setup.clone();
            let app_handle = app.handle().clone();

            // Build native System Tray
            let show_item = MenuItem::with_id(app, "show", "打开 CrossLink 主界面", true, None::<&str>)?;
            let pause_item = MenuItem::with_id(app, "toggle_pause", "暂停 / 恢复共享", true, None::<&str>)?;
            let release_item = MenuItem::with_id(
                app,
                "release_focus",
                "紧急释放焦点 (Ctrl+Alt+Esc)",
                true,
                None::<&str>,
            )?;
            let stop_item = MenuItem::with_id(app, "stop", "停止当前共享", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let quit_item = MenuItem::with_id(app, "quit", "退出 CrossLink", true, None::<&str>)?;

            let tray_menu = Menu::with_items(
                app,
                &[
                    &show_item,
                    &pause_item,
                    &release_item,
                    &stop_item,
                    &sep,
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
                tracing::info!("Main window found; explicitly showing and focusing");
                let saved_theme = engine_setup.saved_theme();
                let target = if saved_theme == "dark" {
                    tauri::Theme::Dark
                } else {
                    tauri::Theme::Light
                };
                let _ = window.set_theme(Some(target));
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            } else {
                tracing::warn!("Main window 'main' not found during setup!");
            }

            // Subscribe to engine events -> push to frontend & update tray tooltip live
            tauri::async_runtime::spawn(async move {
                eng_bg.start_services();
                let mut rx = eng_bg.subscribe();
                loop {
                    match rx.recv().await {
                        Ok(EngineEvent::Snapshot(snap)) => {
                            if let Some(tray) = app_handle.tray_by_id("crosslink-tray") {
                                let _ = tray.set_tooltip(Some(format_tray_tooltip(&snap)));
                            }
                            let _ = app_handle.emit("crosslink://snapshot", snap);
                        }
                        Ok(EngineEvent::TransferProgress(prog)) => {
                            let _ = app_handle.emit("crosslink://transfer", prog);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });

            Ok(())
        })
        .on_window_event(move |window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if engine_close.minimize_to_tray_on_close() {
                    api.prevent_close();
                    let _ = window.hide();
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
            set_window_theme,
        ])
        .run(tauri::generate_context!())
        .expect("error while running CrossLink KVM application");
}
