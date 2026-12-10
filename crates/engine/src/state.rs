use crate::config::{AppConfig, GridPos};
use crosslink_input::PlatformDiagnostics;
use crosslink_net::transfer::TransferProgress;
use crosslink_protocol::{DeviceRole, OsKind, ScreenInfo, TopologyDeviceSnapshot};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectedPeerInfo {
    pub device_id: String,
    pub device_name: String,
    pub os: OsKind,
    pub ip: String,
    pub fingerprint: String,
    pub screen: ScreenInfo,
    pub grid_pos: GridPos,
    pub rtt_ms: Option<u64>,
    pub has_bulk_channel: bool,
    pub udp_fast_lane_active: bool,
    pub is_focused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveFileDragInfo {
    pub transfer_id: String,
    pub peer_name: String,
    pub direction: String,
    pub file_count: u32,
    pub summary: String,
    pub total_bytes: u64,
    pub transferred_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredPeerInfo {
    pub device_id: String,
    pub device_name: String,
    pub os: OsKind,
    pub role: DeviceRole,
    pub ip: String,
    pub port: u16,
    pub fingerprint: String,
    pub screen_width: i32,
    pub screen_height: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardEntryKind {
    Text,
    Image,
    Files,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardHistoryEntry {
    pub id: String,
    pub timestamp: String,
    pub source_device: String,
    pub kind: ClipboardEntryKind,
    pub summary: String,
    pub size_bytes: u64,
    pub transfer_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSnapshot {
    pub role: DeviceRole,
    pub paused: bool,
    pub local_device_id: String,
    pub local_device_name: String,
    pub local_os: OsKind,
    pub local_ip: String,
    pub local_fingerprint: String,
    pub local_screen: ScreenInfo,
    pub active_focus_device_id: String,
    pub active_focus_device_name: String,
    pub client_connected_host: Option<String>,
    pub client_status_message: String,
    pub udp_fast_lane_active: bool,
    pub active_file_drag: Option<ActiveFileDragInfo>,
    pub peers: Vec<ConnectedPeerInfo>,
    pub topology_devices: Vec<TopologyDeviceSnapshot>,
    pub discovered: Vec<DiscoveredPeerInfo>,
    pub transfers: Vec<TransferProgress>,
    pub clipboard_history: Vec<ClipboardHistoryEntry>,
    pub logs: Vec<LogEntry>,
    pub diagnostics: PlatformDiagnostics,
    pub config: AppConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload")]
pub enum EngineEvent {
    Snapshot(EngineSnapshot),
    TransferProgress(TransferProgress),
}
