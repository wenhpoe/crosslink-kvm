export type OsKind = "windows" | "macos" | "linux" | "unknown";
export type DeviceRole = "stopped" | "host" | "client";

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

export interface ConnectedPeerInfo {
  device_id: string;
  device_name: string;
  os: OsKind;
  ip: string;
  fingerprint: string;
  screen: ScreenInfo;
  grid_pos: GridPos;
  rtt_ms: number | null;
  has_bulk_channel: boolean;
  udp_fast_lane_active: boolean;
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
  warnings: string[];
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
  swap_ctrl_meta_for_macos: boolean;
  clipboard_sync_text: boolean;
  clipboard_sync_image: boolean;
  clipboard_sync_files: boolean;
  auto_accept_clipboard_files: boolean;
  max_auto_file_mb: number;
  receive_dir: string;
  minimize_to_tray_on_close: boolean;
  theme: string;
  auto_check_updates: boolean;
  peer_positions: Record<string, GridPos>;
}

export interface EngineSnapshot {
  role: DeviceRole;
  paused: boolean;
  local_device_id: string;
  local_device_name: string;
  local_os: OsKind;
  local_ip: string;
  local_fingerprint: string;
  local_screen: ScreenInfo;
  active_focus_device_id: string;
  active_focus_device_name: string;
  client_connected_host: string | null;
  client_status_message: string;
  udp_fast_lane_active: boolean;
  active_file_drag: ActiveFileDragInfo | null;
  peers: ConnectedPeerInfo[];
  topology_devices: TopologyDeviceSnapshot[];
  discovered: DiscoveredPeerInfo[];
  transfers: TransferProgress[];
  clipboard_history: ClipboardHistoryEntry[];
  logs: LogEntry[];
  diagnostics: PlatformDiagnostics;
  config: AppConfig;
}
