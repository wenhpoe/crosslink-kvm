use crosslink_protocol::{DeviceRole, OsKind, DEFAULT_PORT};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GridPos {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrossOsKeyMode {
    /// Follow each target OS's native modifier semantics:
    /// - Operating macOS: Ctrl -> Control, Win/Meta -> Command, Alt -> Option
    /// - Operating Windows: Control -> Ctrl, Command/Meta -> Win, Option -> Alt
    TargetNative,
    /// Swap Ctrl <-> Command (Meta) across Windows/Linux <-> macOS so primary shortcuts
    /// (Ctrl+C / Cmd+C) stay under the same shortcut muscle memory.
    SwapCtrlMeta,
    /// Swap Alt <-> Meta across Windows/Linux <-> macOS so the physical key right next
    /// to Spacebar (Alt on PC keyboards) acts as macOS Command.
    PhysicalMac,
}

impl Default for CrossOsKeyMode {
    fn default() -> Self {
        Self::TargetNative
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeModifierGate {
    None,
    Ctrl,
    Alt,
    Shift,
}

impl Default for EdgeModifierGate {
    fn default() -> Self {
        Self::None
    }
}

/// Per-device ergonomic tuning & audio mixer profile persisted across sessions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PeerProfile {
    /// Cursor speed multiplier (`0.3` .. `3.0`, default `1.0`).
    pub sensitivity: f32,
    /// Invert vertical mouse wheel direction (auto-enabled across Windows <-> macOS).
    pub invert_scroll_y: bool,
    /// Invert horizontal mouse wheel direction.
    pub invert_scroll_x: bool,
    /// Map Mouse Back/Forward side buttons to macOS Desktop Space switching (`Ctrl+Left`/`Ctrl+Right`).
    pub side_buttons_as_spaces: bool,
    /// LAN Audio Bridge playback gain for this peer (`0.0` .. `1.5`, default `1.0`).
    pub audio_volume: f32,
    /// Mute this peer in the Host LAN Audio Bridge mixer.
    pub audio_muted: bool,
}

impl Default for PeerProfile {
    fn default() -> Self {
        Self {
            sensitivity: 1.0,
            invert_scroll_y: false,
            invert_scroll_x: false,
            side_buttons_as_spaces: true,
            audio_volume: 1.0,
            audio_muted: false,
        }
    }
}

impl PeerProfile {
    pub fn default_for_os(_local_os: OsKind, remote_os: OsKind) -> Self {
        Self {
            sensitivity: 1.0,
            invert_scroll_y: false,
            invert_scroll_x: false,
            side_buttons_as_spaces: remote_os == OsKind::MacOS,
            audio_volume: 1.0,
            audio_muted: false,
        }
    }
}

/// Remembered peer identity for Wake-on-LAN remote wakeups when offline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RememberedPeer {
    pub device_id: String,
    pub device_name: String,
    pub os: OsKind,
    pub last_ip: String,
    pub mac_address: String,
    pub last_seen: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub device_id: String,
    pub device_name: String,
    pub port: u16,
    pub pin: String,
    pub preferred_role: DeviceRole,
    /// Absent on versions which remembered the last role even after Stop.
    #[serde(default)]
    pub session_paused: Option<bool>,
    pub last_host_addr: String,
    pub edge_switch_delay_ms: u64,
    pub corner_dead_zone_px: i32,
    pub cross_os_key_mode: CrossOsKeyMode,
    pub swap_ctrl_meta_for_macos: bool,
    // Pro Ergonomics & Visual Feedback (v0.2.0)
    pub fullscreen_guard_enabled: bool,
    pub edge_barrier_threshold_px: i32,
    pub edge_modifier_gate: EdgeModifierGate,
    pub overlay_effects_enabled: bool,
    // LAN Audio Bridge & Live Preview (v0.2.0)
    pub audio_bridge_enabled: bool,
    pub live_oled_peek_enabled: bool,
    // Clipboard & Transfer
    pub clipboard_sync_text: bool,
    pub clipboard_sync_image: bool,
    pub clipboard_sync_files: bool,
    pub auto_accept_clipboard_files: bool,
    pub max_auto_file_mb: u64,
    pub receive_dir: String,
    pub minimize_to_tray_on_close: bool,
    pub theme: String,
    pub auto_check_updates: bool,
    /// Customizable global screenshot hotkey (default `"Ctrl+Alt+A"`, hot-reloaded without restart).
    pub snip_hotkey: String,
    pub peer_positions: HashMap<String, GridPos>,
    pub peer_profiles: HashMap<String, PeerProfile>,
    pub remembered_peers: Vec<RememberedPeer>,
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
            session_paused: Some(false),
            last_host_addr: String::new(),
            edge_switch_delay_ms: 30,
            corner_dead_zone_px: 28,
            cross_os_key_mode: CrossOsKeyMode::TargetNative,
            swap_ctrl_meta_for_macos: false,
            fullscreen_guard_enabled: true,
            edge_barrier_threshold_px: 0,
            edge_modifier_gate: EdgeModifierGate::None,
            overlay_effects_enabled: true,
            audio_bridge_enabled: false,
            live_oled_peek_enabled: false,
            clipboard_sync_text: true,
            clipboard_sync_image: true,
            clipboard_sync_files: true,
            auto_accept_clipboard_files: true,
            max_auto_file_mb: 256,
            receive_dir,
            minimize_to_tray_on_close: true,
            theme: "light".to_string(),
            auto_check_updates: true,
            snip_hotkey: "Ctrl+Alt+A".to_string(),
            peer_positions: HashMap::new(),
            peer_profiles: HashMap::new(),
            remembered_peers: Vec::new(),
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
        Self::load_from(&config_path())
    }

    pub(crate) fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str::<AppConfig>(&raw) {
                Ok(cfg) => {
                    tracing::info!(target: "crosslink_audit", event = "config.loaded");
                    return cfg;
                }
                Err(e) => tracing::warn!(target: "crosslink_audit", event = "config.invalid", line = e.line()),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!(target: "crosslink_audit", event = "config.first_run");
            }
            Err(e) => tracing::warn!(target: "crosslink_audit", event = "config.read_failed", kind = ?e.kind()),
        }
        let cfg = AppConfig::default();
        if !path.exists() {
            let _ = cfg.save_to(path);
        }
        cfg
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&config_path())
    }

    pub(crate) fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let result = self.write_config(path);
        match &result {
            Ok(()) => tracing::debug!(target: "crosslink_audit", event = "config.saved"),
            Err(e) => tracing::error!(target: "crosslink_audit", event = "config.write_failed", kind = ?e.kind()),
        }
        result
    }

    fn write_config(&self, path: &Path) -> std::io::Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        // Never truncate the current pairing and layout during an update or restart.
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut file, self).map_err(std::io::Error::other)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|err| err.error)?;
        Ok(())
    }

    pub fn profile_for(&self, device_id: &str, remote_os: OsKind) -> PeerProfile {
        self.peer_profiles
            .get(device_id)
            .cloned()
            .unwrap_or_else(|| PeerProfile::default_for_os(OsKind::current(), remote_os))
    }

    pub fn upsert_remembered_peer(&mut self, peer: RememberedPeer) {
        if let Some(existing) = self
            .remembered_peers
            .iter_mut()
            .find(|p| p.device_id == peer.device_id || p.mac_address == peer.mac_address)
        {
            *existing = peer;
        } else {
            self.remembered_peers.push(peer);
            if self.remembered_peers.len() > 16 {
                self.remembered_peers.remove(0);
            }
        }
    }
}
