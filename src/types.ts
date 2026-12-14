export type OsKind = "windows" | "macos" | "linux" | "unknown";
export type DeviceRole = "stopped" | "host" | "client";
export type Edge = "left" | "right" | "top" | "bottom";
export type EdgeModifierGate = "none" | "ctrl" | "alt" | "shift";
export type CrossOsKeyMode = "target_native" | "swap_ctrl_meta" | "physical_mac";
export type StreamQuality = "piplive" | "sidecarhd";
export type DropTargetKind = "desktop" | "directory" | "app_window" | "receive_dir";

export interface GridPos {
  x: number;
  y: number;
}

export interface MonitorRect {
  x: number;
  y: number;
  width: number;
  height: number;
  scale_factor: number;
  is_primary: boolean;
}

export interface ScreenInfo {
  virtual_x: number;
  virtual_y: number;
  virtual_width: number;
  virtual_height: number;
  monitors: MonitorRect[];
}

export type DesktopStatus = "unsupported" | "no_display" | "needs_consent" | "ready" | "paused";

export interface PeerProfile {
  display_mode: "normal" | "headless";
  sensitivity: number;
  invert_scroll_y: boolean;
  invert_scroll_x: boolean;
  side_buttons_as_spaces: boolean;
}

export interface RememberedPeer {
  device_id: string;
  device_name: string;
  os: OsKind;
  last_ip: string;
  mac_address: string;
  last_seen: string;
}

export interface ConnectedPeerInfo {
  device_id: string;
  device_name: string;
  os: OsKind;
  ip: string;
  fingerprint: string;
  mac_address: string | null;
  screen: ScreenInfo;
  grid_pos: GridPos;
  rtt_ms: number | null;
  has_bulk_channel: boolean;
  udp_fast_lane_active: boolean;
  virtual_display_supported: boolean;
  screen_streaming: boolean;
  inject_ready: boolean;
  desktop_status: DesktopStatus;
  profile: PeerProfile;
  is_focused: boolean;
}

export interface ActiveFileDragInfo {
  transfer_id: string;
  peer_name: string;
  direction: "outgoing" | "incoming" | string;
  file_count: number;
  summary: string;
  total_bytes: number;
  transferred_bytes: number;
  target_kind?: DropTargetKind | null;
  target_label?: string | null;
}

export interface TopologyDeviceSnapshot {
  device_id: string;
  device_name: string;
  os: OsKind;
  ip: string;
  fingerprint: string;
  screen: ScreenInfo;
  grid_x: number;
  grid_y: number;
  is_host: boolean;
  rtt_ms: number | null;
}

export interface DiscoveredPeerInfo {
  device_id: string;
  device_name: string;
  os: OsKind;
  role: DeviceRole;
  ip: string;
  port: number;
  fingerprint: string;
  screen_width: number;
  screen_height: number;
}

export interface TransferProgress {
  transfer_id: string;
  peer_name: string;
  direction: "send" | "receive";
  status: "inprogress" | "completed" | "failed" | "cancelled";
  current_file: string;
  completed_files: number;
  total_files: number;
  transferred_bytes: number;
  total_bytes: number;
  saved_paths: string[];
  error: string | null;
}

export interface ClipboardHistoryEntry {
  id: string;
  timestamp: string;
  source_device: string;
  kind: "text" | "image" | "files";
  summary: string;
  size_bytes: number;
  transfer_id: string | null;
}

export interface VaultItem {
  id: string;
  timestamp: string;
  source_device: string;
  kind: "text" | "image" | "files";
  summary: string;
  full_text: string | null;
  image_thumb_url: string | null;
  file_paths: string[];
  size_bytes: number;
  pinned: boolean;
  content_hash_hex: string;
}

export interface LogEntry {
  timestamp: string;
  level: string;
  message: string;
}

export interface PlatformDiagnostics {
  os: OsKind;
  display_server: string;
  capture_ready: boolean;
  inject_ready: boolean;
  is_elevated?: boolean;
  warnings: string[];
}

export type OverlayEffectEvent =
  | {
      effect: "edge_portal";
      edge: Edge;
      normalized_pos: number;
      target_name: string;
      incoming: boolean;
    }
  | {
      effect: "cursor_sonar";
      norm_x: number;
      norm_y: number;
      label: string;
    }
  | {
      effect: "drag_badge";
      visible: boolean;
      summary: string;
      progress_pct: number;
      target_label?: string | null;
      target_kind?: DropTargetKind | null;
    }
  | {
      effect: "drag_cursor";
      visible: boolean;
      norm_x: number;
      norm_y: number;
      file_count: number;
      summary: string;
      progress_pct: number;
      transfer_ready: boolean;
      dropping: boolean;
      target_kind: DropTargetKind;
      target_label: string;
      target_path?: string | null;
    }
  | {
      effect: "drag_drop_result";
      success: boolean;
      norm_x?: number | null;
      norm_y?: number | null;
      title: string;
      subtitle: string;
      destination_path?: string | null;
      target_kind: DropTargetKind;
    }
  | {
      effect: "handoff_toast";
      from_device: string;
      kind: string;
      preview: string;
    };

export interface ScreenFrameEvent {
  device_id: string;
  monitor_index: number;
  width: number;
  height: number;
  quality: StreamQuality;
  data_url: string;
}

export interface AppConfig {
  device_id: string;
  device_name: string;
  port: number;
  pin: string;
  preferred_role: DeviceRole;
  last_host_addr: string;
  edge_switch_delay_ms: number;
  corner_dead_zone_px: number;
  cross_os_key_mode: CrossOsKeyMode;
  swap_ctrl_meta_for_macos: boolean;
  fullscreen_guard_enabled: boolean;
  edge_barrier_threshold_px: number;
  edge_modifier_gate: EdgeModifierGate;
  overlay_effects_enabled: boolean;
  clipboard_sync_text: boolean;
  clipboard_sync_image: boolean;
  clipboard_sync_files: boolean;
  auto_accept_clipboard_files: boolean;
  max_auto_file_mb: number;
  receive_dir: string;
  minimize_to_tray_on_close: boolean;
  theme: string;
  auto_check_updates: boolean;
  snip_hotkey: string;
  peer_positions: Record<string, GridPos>;
  peer_profiles: Record<string, PeerProfile>;
  remembered_peers: RememberedPeer[];
  desktop_auto_allow_hosts?: string[];
}

export interface EngineSnapshot {
  role: DeviceRole;
  paused: boolean;
  local_device_id: string;
  local_device_name: string;
  local_os: OsKind;
  local_ip: string;
  local_mac_address: string | null;
  local_fingerprint: string;
  local_screen: ScreenInfo;
  local_virtual_display_supported: boolean;
  active_focus_device_id: string;
  active_focus_device_name: string;
  client_connected_host: string | null;
  client_status_message: string;
  desktop_status: DesktopStatus;
  desktop_virtual: boolean;
  desktop_allowed: boolean;
  desktop_auto_allowed: boolean;
  grant_id: string;
  udp_fast_lane_active: boolean;
  sidecar_active_peer_id: string | null;
  sidecar_is_virtual: boolean;
  active_file_drag: ActiveFileDragInfo | null;
  peers: ConnectedPeerInfo[];
  topology_devices: TopologyDeviceSnapshot[];
  discovered: DiscoveredPeerInfo[];
  transfers: TransferProgress[];
  clipboard_history: ClipboardHistoryEntry[];
  vault_items: VaultItem[];
  logs: LogEntry[];
  diagnostics: PlatformDiagnostics;
  config: AppConfig;
}
