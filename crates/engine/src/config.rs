use crosslink_protocol::{DeviceRole, DEFAULT_PORT};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GridPos {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub device_id: String,
    pub device_name: String,
    pub port: u16,
    pub pin: String,
    pub preferred_role: DeviceRole,
    pub last_host_addr: String,
    pub edge_switch_delay_ms: u64,
    pub corner_dead_zone_px: i32,
    pub swap_ctrl_meta_for_macos: bool,
    pub clipboard_sync_text: bool,
    pub clipboard_sync_image: bool,
    pub clipboard_sync_files: bool,
    pub auto_accept_clipboard_files: bool,
    pub max_auto_file_mb: u64,
    pub receive_dir: String,
    pub minimize_to_tray_on_close: bool,
    pub theme: String,
    pub auto_check_updates: bool,
    pub peer_positions: HashMap<String, GridPos>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let host_name = hostname::get()
            .map(|h| h.to_string_lossy().to_string())
            .unwrap_or_else(|_| "My-Computer".to_string());

        let receive_dir = dirs::download_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("CrossLink")
            .to_string_lossy()
            .to_string();

        Self {
            device_id: Uuid::new_v4().to_string(),
            device_name: host_name,
            port: DEFAULT_PORT,
            pin: generate_pin(),
            preferred_role: DeviceRole::Stopped,
            last_host_addr: String::new(),
            edge_switch_delay_ms: 30,
            corner_dead_zone_px: 28,
            swap_ctrl_meta_for_macos: true,
            clipboard_sync_text: true,
            clipboard_sync_image: true,
            clipboard_sync_files: true,
            auto_accept_clipboard_files: true,
            max_auto_file_mb: 256,
            receive_dir,
            minimize_to_tray_on_close: true,
            theme: "light".to_string(),
            auto_check_updates: true,
            peer_positions: HashMap::new(),
        }
    }
}

pub fn generate_pin() -> String {
    let mut rng = rand::thread_rng();
    let num: u32 = rng.gen_range(100_000..=999_999);
    format!("{num:06}")
}

pub fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("CrossLink")
        .join("config.json")
}

impl AppConfig {
    pub fn load_or_create() -> Self {
        let path = config_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<AppConfig>(&raw) {
                return cfg;
            }
        }
        let cfg = AppConfig::default();
        let _ = cfg.save();
        cfg
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        fs::write(path, json)
    }
}
