use crate::config::{AppConfig, GridPos, PeerProfile};
use crate::vault::VaultItem;
use crosslink_input::PlatformDiagnostics;
use crosslink_net::transfer::TransferProgress;
use crosslink_protocol::{
    DeviceRole, DropTargetKind, Edge, OsKind, ScreenInfo, StreamQuality, TopologyDeviceSnapshot,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectedPeerInfo {
    pub device_id: String,
    pub device_name: String,
    pub os: OsKind,
    pub ip: String,
    pub fingerprint: String,
    pub mac_address: Option<String>,
    pub screen: ScreenInfo,
    pub grid_pos: GridPos,
    pub rtt_ms: Option<u64>,
    pub has_bulk_channel: bool,
    pub udp_fast_lane_active: bool,
    pub virtual_display_supported: bool,
    pub screen_streaming: bool,
    pub inject_ready: bool,
    pub desktop_status: crosslink_protocol::DesktopStatus,
    pub profile: PeerProfile,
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
    #[serde(default)]
    pub target_kind: Option<DropTargetKind>,
    #[serde(default)]
    pub target_label: Option<String>,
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
#[serde(tag = "effect", rename_all = "snake_case")]
pub enum OverlayEffectEvent {
    EdgePortal {
        edge: Edge,
        normalized_pos: f32,
        target_name: String,
        incoming: bool,
    },
    CursorSonar {
        norm_x: f32,
        norm_y: f32,
        label: String,
    },
    DragBadge {
        visible: bool,
        summary: String,
        progress_pct: u8,
        #[serde(default)]
        target_label: Option<String>,
        #[serde(default)]
        target_kind: Option<DropTargetKind>,
    },
    /// Cursor-following floating drag ghost shown on the receiving Client screen,
    /// displaying live transfer progress and the exact folder/app target under the cursor.
    DragCursor {
        visible: bool,
        norm_x: f32,
        norm_y: f32,
        file_count: u32,
        summary: String,
        progress_pct: u8,
        transfer_ready: bool,
        dropping: bool,
        target_kind: DropTargetKind,
        target_label: String,
        target_path: Option<String>,
    },
    /// Unmistakable visual drop confirmation (optional ripple at drop coordinates + rich result card)
    /// shown on both Client and Host screens once cross-screen file delivery finishes.
    DragDropResult {
        success: bool,
        norm_x: Option<f32>,
        norm_y: Option<f32>,
        title: String,
        subtitle: String,
        destination_path: Option<String>,
        target_kind: DropTargetKind,
    },
    HandoffToast {
        from_device: String,
        kind: String,
        preview: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenFrameEvent {
    pub device_id: String,
    pub monitor_index: u32,
    pub width: u32,
    pub height: u32,
    pub quality: StreamQuality,
    pub data_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum UiActionEvent {
    OpenDesktop {
        id: String,
        monitors: Vec<crosslink_protocol::MonitorRect>,
    },
    ToggleClipboardVault,
    OpenSidecar {
        host_name: String,
        width: u32,
        height: u32,
    },
    CloseSidecar,
    /// Open the local fullscreen free-region screenshot & annotation overlay (`#snip`).
    OpenSnip,
    /// Spawn a floating always-on-top sticky Pin window (`#pin`) on this machine.
    OpenPin {
        pin_id: String,
        origin_device_name: String,
        logical_width: u32,
        logical_height: u32,
        scale: f32,
        opacity: f32,
        entry_edge: Option<Edge>,
        normalized_pos: f32,
        carry_mode: bool,
        png_bytes: Vec<u8>,
    },
    /// Anchor a carry-mode floating Pin in place when remote drag mouse button is released.
    PinCarryDropped {
        pin_id: String,
    },
    /// Host's cursor pushed against a connected edge while LButton is held: if this machine
    /// is actively dragging a floating Pin, hand it off across `edge` immediately!
    PinEdgeProbe {
        edge: Edge,
        normalized_pos: f32,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSnapshot {
    pub role: DeviceRole,
    pub paused: bool,
    pub local_device_id: String,
    pub local_device_name: String,
    pub local_os: OsKind,
    pub local_ip: String,
    pub local_mac_address: Option<String>,
    pub local_fingerprint: String,
    pub local_screen: ScreenInfo,
    pub local_virtual_display_supported: bool,
    pub active_focus_device_id: String,
    pub active_focus_device_name: String,
    pub client_connected_host: Option<String>,
    pub client_status_message: String,
    pub desktop_status: crosslink_protocol::DesktopStatus,
    pub desktop_virtual: bool,
    pub desktop_allowed: bool,
    pub desktop_auto_allowed: bool,
    pub grant_id: String,
    pub udp_fast_lane_active: bool,
    pub sidecar_active_peer_id: Option<String>,
    pub sidecar_is_virtual: bool,
    pub active_file_drag: Option<ActiveFileDragInfo>,
    pub peers: Vec<ConnectedPeerInfo>,
    pub topology_devices: Vec<TopologyDeviceSnapshot>,
    pub discovered: Vec<DiscoveredPeerInfo>,
    pub transfers: Vec<TransferProgress>,
    pub clipboard_history: Vec<ClipboardHistoryEntry>,
    pub vault_items: Vec<VaultItem>,
    pub logs: Vec<LogEntry>,
    pub diagnostics: PlatformDiagnostics,
    pub config: AppConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload")]
pub enum EngineEvent {
    Snapshot(EngineSnapshot),
    TransferProgress(TransferProgress),
    OverlayEffect(OverlayEffectEvent),
    ScreenFrame(ScreenFrameEvent),
    UiAction(UiActionEvent),
}
