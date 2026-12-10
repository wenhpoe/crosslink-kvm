pub mod config;
pub mod state;
pub mod topology;

use crate::config::{generate_pin, AppConfig, GridPos};
use crate::state::{
    ActiveFileDragInfo, ClipboardEntryKind, ClipboardHistoryEntry, ConnectedPeerInfo,
    DiscoveredPeerInfo, EngineEvent, EngineSnapshot, LogEntry,
};
use crate::topology::{detect_edge_hit, reentry_coords, TopologyMap, HOST_NODE_ID};
use chrono::Local;
use crosslink_clipboard::{ClipboardManager, ClipboardOptions, LocalClipboardItem};
use crosslink_input::{
    check_platform_diagnostics, create_injector, edge_entry_coords, focus_window_under_cursor,
    get_screen_info, is_cursor_over_desktop, start_capture, CapturedEvent, InputCaptureHandle,
    InputInjector,
};
use crosslink_net::crypto::compute_fingerprint;
use crosslink_net::discovery::{local_lan_ipv4, DiscoveryService};
use crosslink_net::transfer::{
    build_file_offers, collect_transfer_entries, receive_bulk_item, send_clipboard_image_bulk,
    send_files, BulkReceivedItem, TransferDirection, TransferProgress, TransferStatus,
};
use crosslink_net::{accept_handshake, connect_handshake, UdpFastClient, UdpFastHost, UdpPeerHandle};
use crosslink_protocol::{
    ChannelKind, ClipboardPayload, ControlMessage, DeviceIdentity, DeviceRole, DiscoveryBeacon,
    Edge, FileDropBehavior, InputEvent, KeyCode, OsKind, ScreenInfo, TopologyDeviceSnapshot,
    PROTOCOL_VERSION,
};
use parking_lot::RwLock;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{debug, info, warn};
use uuid::Uuid;

const CLIPBOARD_IMAGE_BULK_THRESHOLD: usize = 64 * 1024;

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn now_hms() -> String {
    Local::now().format("%H:%M:%S").to_string()
}

#[derive(Clone)]
enum BulkSendJob {
    Files {
        transfer_id: String,
        entries: Vec<(String, PathBuf, u64)>,
        drop_behavior: FileDropBehavior,
    },
    ClipboardImage {
        origin_device_id: String,
        content_hash: [u8; 32],
        width: u32,
        height: u32,
        png_bytes: Vec<u8>,
    },
}

struct PeerHandle {
    identity: DeviceIdentity,
    ip: String,
    screen: ScreenInfo,
    rtt_ms: Option<u64>,
    control_tx: mpsc::Sender<ControlMessage>,
    bulk_tx: Option<mpsc::Sender<BulkSendJob>>,
    udp_peer: Option<Arc<UdpPeerHandle>>,
    shutdown_tx: watch::Sender<bool>,
}

#[derive(Debug, Clone)]
struct OutgoingFileDrag {
    transfer_id: String,
    target_device_id: String,
    target_device_name: String,
    file_count: u32,
    summary: String,
    total_bytes: u64,
    transferred_bytes: u64,
}

#[derive(Debug, Clone)]
struct IncomingFileDrag {
    transfer_id: String,
    host_name: String,
    file_count: u32,
    summary: String,
    total_bytes: u64,
    transferred_bytes: u64,
    dropped: bool,
    cancelled: bool,
    saved_paths: Option<(PathBuf, Vec<PathBuf>)>,
}

/// Thread-local cache inside `crosslink-host-router` so high-frequency `MouseMoveRel`
/// events bypass `RwLock` and `ScreenInfo` clones completely.
struct HotRemoteState {
    version: u64,
    device_id: String,
    os: OsKind,
    screen: ScreenInfo,
    cursor_x: i32,
    cursor_y: i32,
    control_tx: mpsc::Sender<ControlMessage>,
    udp_peer: Option<Arc<UdpPeerHandle>>,
    swap_macos: bool,
}

#[derive(Debug, Clone)]
enum ActiveTarget {
    Local,
    Remote {
        device_id: String,
        device_name: String,
        os: OsKind,
        screen: ScreenInfo,
        cursor_x: i32,
        cursor_y: i32,
    },
}

struct RuntimeInner {
    role: DeviceRole,
    paused: bool,
    config: AppConfig,
    local_screen: ScreenInfo,
    local_fingerprint: String,
    active_target: ActiveTarget,
    client_connected_host: Option<String>,
    client_host_device_id: Option<String>,
    client_status_message: String,
    client_is_focused: bool,
    client_topology_devices: Vec<TopologyDeviceSnapshot>,
    client_active_focus_id: Option<String>,
    client_control_tx: Option<mpsc::Sender<ControlMessage>>,
    client_bulk_tx: Option<mpsc::Sender<BulkSendJob>>,
    client_udp_active: bool,
    peers: HashMap<String, PeerHandle>,
    topology: TopologyMap,
    pending_offers: HashMap<String, Vec<(String, PathBuf, u64)>>,
    outgoing_file_drag: Option<OutgoingFileDrag>,
    incoming_file_drag: Option<IncomingFileDrag>,
    transfers: HashMap<String, TransferProgress>,
    clipboard_history: VecDeque<ClipboardHistoryEntry>,
    logs: VecDeque<LogEntry>,
    capture_handle: Option<Arc<Box<dyn InputCaptureHandle>>>,
    udp_host: Option<Arc<UdpFastHost>>,
    session_shutdown: Option<watch::Sender<bool>>,
}

pub struct KvmEngine {
    inner: Arc<RwLock<RuntimeInner>>,
    clipboard: Arc<ClipboardManager>,
    discovery: RwLock<Option<DiscoveryService>>,
    client_injector: RwLock<Option<Arc<Box<dyn InputInjector>>>>,
    events_tx: broadcast::Sender<EngineEvent>,
    clipboard_seq: Arc<AtomicU64>,
    paused_atomic: Arc<AtomicBool>,
    hot_state_version: Arc<AtomicU64>,
    services_started: AtomicBool,
}

impl KvmEngine {
    pub fn new() -> Arc<Self> {
        let config = AppConfig::load_or_create();
        let local_screen = get_screen_info();
        let local_fingerprint = compute_fingerprint(&config.device_id);
        let saved_host_pos = config
            .peer_positions
            .get(HOST_NODE_ID)
            .copied()
            .unwrap_or(GridPos { x: 0, y: 0 });
        let topology = TopologyMap::new_with_host_pos(local_screen.clone(), saved_host_pos);

        let cb_opts = ClipboardOptions {
            sync_text: config.clipboard_sync_text,
            sync_image: config.clipboard_sync_image,
            sync_files: config.clipboard_sync_files,
            ..Default::default()
        };
        let clipboard = Arc::new(ClipboardManager::new(cb_opts));
        let (events_tx, _) = broadcast::channel(128);

        let inner = Arc::new(RwLock::new(RuntimeInner {
            role: DeviceRole::Stopped,
            paused: false,
            config,
            local_screen,
            local_fingerprint,
            active_target: ActiveTarget::Local,
            client_connected_host: None,
            client_host_device_id: None,
            client_status_message: "未连接".to_string(),
            client_is_focused: false,
            client_topology_devices: Vec::new(),
            client_active_focus_id: None,
            client_control_tx: None,
            client_bulk_tx: None,
            client_udp_active: false,
            peers: HashMap::new(),
            topology,
            pending_offers: HashMap::new(),
            outgoing_file_drag: None,
            incoming_file_drag: None,
            transfers: HashMap::new(),
            clipboard_history: VecDeque::with_capacity(32),
            logs: VecDeque::with_capacity(120),
            capture_handle: None,
            udp_host: None,
            session_shutdown: None,
        }));

        let engine = Arc::new(Self {
            inner,
            clipboard,
            discovery: RwLock::new(None),
            client_injector: RwLock::new(None),
            events_tx,
            clipboard_seq: Arc::new(AtomicU64::new(1)),
            paused_atomic: Arc::new(AtomicBool::new(false)),
            hot_state_version: Arc::new(AtomicU64::new(1)),
            services_started: AtomicBool::new(false),
        });

        engine.push_log("info", "CrossLink KVM 引擎初始化完成");
        engine
    }

    /// Must be called once from inside a Tokio runtime context (e.g. `tauri::async_runtime::spawn`).
    pub fn start_services(self: &Arc<Self>) {
        if self.services_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let initial_beacon = {
            let g = self.inner.read();
            DiscoveryBeacon {
                protocol_version: PROTOCOL_VERSION,
                device_id: g.config.device_id.clone(),
                device_name: g.config.device_name.clone(),
                os: OsKind::current(),
                role: g.role,
                port: g.config.port,
                fingerprint: g.local_fingerprint.clone(),
                screen_width: g.local_screen.virtual_width,
                screen_height: g.local_screen.virtual_height,
            }
        };
        *self.discovery.write() = Some(DiscoveryService::start(initial_beacon));
        self.start_clipboard_watcher();

        // Periodic UI refresh for LAN discovery list updates.
        let eng = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(3));
            loop {
                ticker.tick().await;
                eng.emit_snapshot().await;
            }
        });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events_tx.subscribe()
    }

    pub async fn snapshot(&self) -> EngineSnapshot {
        let discovered_raw = {
            let opt = self.discovery.read();
            opt.as_ref().map(|d| d.peers_handle())
        };
        let discovered: Vec<DiscoveredPeerInfo> = match discovered_raw {
            Some(list_fut) => list_fut
                .await
                .into_iter()
                .map(|p| DiscoveredPeerInfo {
                    device_id: p.beacon.device_id,
                    device_name: p.beacon.device_name,
                    os: p.beacon.os,
                    role: p.beacon.role,
                    ip: p.ip.to_string(),
                    port: p.beacon.port,
                    fingerprint: p.beacon.fingerprint,
                    screen_width: p.beacon.screen_width,
                    screen_height: p.beacon.screen_height,
                })
                .collect(),
            None => Vec::new(),
        };

        let g = self.inner.read();
        let local_ip = local_lan_ipv4();
        let (active_id, active_name) = match g.role {
            DeviceRole::Host => match &g.active_target {
                ActiveTarget::Local => (g.config.device_id.clone(), g.config.device_name.clone()),
                ActiveTarget::Remote {
                    device_id,
                    device_name,
                    ..
                } => (device_id.clone(), device_name.clone()),
            },
            DeviceRole::Client => {
                if let Some(ref focused_id) = g.client_active_focus_id {
                    let focused_name = g
                        .client_topology_devices
                        .iter()
                        .find(|d| &d.device_id == focused_id)
                        .map(|d| d.device_name.clone())
                        .unwrap_or_else(|| {
                            if focused_id == &g.config.device_id {
                                g.config.device_name.clone()
                            } else {
                                g.client_connected_host
                                    .clone()
                                    .unwrap_or_else(|| "主控端".into())
                            }
                        });
                    (focused_id.clone(), focused_name)
                } else if g.client_is_focused {
                    (g.config.device_id.clone(), g.config.device_name.clone())
                } else {
                    (
                        g.client_host_device_id
                            .clone()
                            .unwrap_or_else(|| "host".into()),
                        g.client_connected_host
                            .clone()
                            .unwrap_or_else(|| "主控端".into()),
                    )
                }
            }
            DeviceRole::Stopped => (g.config.device_id.clone(), g.config.device_name.clone()),
        };

        let mut peers: Vec<ConnectedPeerInfo> = g
            .peers
            .values()
            .map(|p| {
                let grid_pos = g
                    .topology
                    .get(&p.identity.device_id)
                    .map(|n| n.pos)
                    .unwrap_or(GridPos { x: 1, y: 0 });
                let is_focused = matches!(
                    &g.active_target,
                    ActiveTarget::Remote { device_id, .. } if device_id == &p.identity.device_id
                );
                ConnectedPeerInfo {
                    device_id: p.identity.device_id.clone(),
                    device_name: p.identity.device_name.clone(),
                    os: p.identity.os,
                    ip: p.ip.clone(),
                    fingerprint: p.identity.fingerprint.clone(),
                    screen: p.screen.clone(),
                    grid_pos,
                    rtt_ms: p.rtt_ms,
                    has_bulk_channel: p.bulk_tx.is_some(),
                    udp_fast_lane_active: p
                        .udp_peer
                        .as_ref()
                        .map(|u| u.is_active())
                        .unwrap_or(false),
                    is_focused,
                }
            })
            .collect();
        peers.sort_by(|a, b| a.device_name.cmp(&b.device_name));

        let udp_fast_lane_active = match g.role {
            DeviceRole::Host => peers.iter().any(|p| p.udp_fast_lane_active),
            DeviceRole::Client => g.client_udp_active,
            DeviceRole::Stopped => false,
        };

        let active_file_drag = if let Some(ref d) = g.outgoing_file_drag {
            Some(ActiveFileDragInfo {
                transfer_id: d.transfer_id.clone(),
                peer_name: d.target_device_name.clone(),
                direction: "outgoing".to_string(),
                file_count: d.file_count,
                summary: d.summary.clone(),
                total_bytes: d.total_bytes,
                transferred_bytes: d.transferred_bytes,
            })
        } else if let Some(ref d) = g.incoming_file_drag {
            if !d.cancelled {
                Some(ActiveFileDragInfo {
                    transfer_id: d.transfer_id.clone(),
                    peer_name: d.host_name.clone(),
                    direction: "incoming".to_string(),
                    file_count: d.file_count,
                    summary: d.summary.clone(),
                    total_bytes: d.total_bytes,
                    transferred_bytes: d.transferred_bytes,
                })
            } else {
                None
            }
        } else {
            None
        };

        let topology_devices: Vec<TopologyDeviceSnapshot> = match g.role {
            DeviceRole::Host => Self::build_host_topology_devices(&g, &local_ip),
            DeviceRole::Client if !g.client_topology_devices.is_empty() => {
                g.client_topology_devices.clone()
            }
            _ => {
                let hp = g.topology.host_pos();
                vec![TopologyDeviceSnapshot {
                    device_id: g.config.device_id.clone(),
                    device_name: g.config.device_name.clone(),
                    os: OsKind::current(),
                    ip: local_ip.clone(),
                    fingerprint: g.local_fingerprint.clone(),
                    screen: g.local_screen.clone(),
                    grid_x: hp.x,
                    grid_y: hp.y,
                    is_host: g.role != DeviceRole::Client,
                    rtt_ms: None,
                }]
            }
        };

        let mut transfers: Vec<TransferProgress> = g.transfers.values().cloned().collect();
        transfers.reverse();

        EngineSnapshot {
            role: g.role,
            paused: g.paused,
            local_device_id: g.config.device_id.clone(),
            local_device_name: g.config.device_name.clone(),
            local_os: OsKind::current(),
            local_ip,
            local_fingerprint: g.local_fingerprint.clone(),
            local_screen: g.local_screen.clone(),
            active_focus_device_id: active_id,
            active_focus_device_name: active_name,
            client_connected_host: g.client_connected_host.clone(),
            client_status_message: g.client_status_message.clone(),
            udp_fast_lane_active,
            active_file_drag,
            peers,
            topology_devices,
            discovered,
            transfers,
            clipboard_history: g.clipboard_history.iter().cloned().collect(),
            logs: g.logs.iter().cloned().collect(),
            diagnostics: check_platform_diagnostics(),
            config: g.config.clone(),
        }
    }

    fn build_host_topology_devices(
        g: &RuntimeInner,
        local_ip: &str,
    ) -> Vec<TopologyDeviceSnapshot> {
        let hp = g.topology.host_pos();
        let mut list = Vec::with_capacity(1 + g.peers.len());
        list.push(TopologyDeviceSnapshot {
            device_id: g.config.device_id.clone(),
            device_name: g.config.device_name.clone(),
            os: OsKind::current(),
            ip: local_ip.to_string(),
            fingerprint: g.local_fingerprint.clone(),
            screen: g.local_screen.clone(),
            grid_x: hp.x,
            grid_y: hp.y,
            is_host: true,
            rtt_ms: None,
        });
        for p in g.peers.values() {
            let pos = g
                .topology
                .get(&p.identity.device_id)
                .map(|n| n.pos)
                .unwrap_or(GridPos { x: 1, y: 0 });
            list.push(TopologyDeviceSnapshot {
                device_id: p.identity.device_id.clone(),
                device_name: p.identity.device_name.clone(),
                os: p.identity.os,
                ip: p.ip.clone(),
                fingerprint: p.identity.fingerprint.clone(),
                screen: p.screen.clone(),
                grid_x: pos.x,
                grid_y: pos.y,
                is_host: false,
                rtt_ms: p.rtt_ms,
            });
        }
        list
    }

    fn broadcast_topology_sync(&self) {
        let (msg, senders) = {
            let g = self.inner.read();
            if g.role != DeviceRole::Host || g.peers.is_empty() {
                return;
            }
            let local_ip = local_lan_ipv4();
            let devices = Self::build_host_topology_devices(&g, &local_ip);
            let active_focus_device_id = match &g.active_target {
                ActiveTarget::Local => g.config.device_id.clone(),
                ActiveTarget::Remote { device_id, .. } => device_id.clone(),
            };
            let senders: Vec<mpsc::Sender<ControlMessage>> =
                g.peers.values().map(|p| p.control_tx.clone()).collect();
            (
                ControlMessage::TopologySync {
                    devices,
                    active_focus_device_id,
                },
                senders,
            )
        };
        for tx in senders {
            let _ = tx.try_send(msg.clone());
        }
    }

    pub async fn emit_snapshot(self: &Arc<Self>) {
        let snap = self.snapshot().await;
        let _ = self.events_tx.send(EngineEvent::Snapshot(snap));
    }

    fn push_log(&self, level: &str, msg: impl Into<String>) {
        let message = msg.into();
        match level {
            "error" => warn!("[engine] {message}"),
            "warn" => warn!("[engine] {message}"),
            _ => info!("[engine] {message}"),
        }
        let mut g = self.inner.write();
        if g.logs.len() >= 100 {
            g.logs.pop_front();
        }
        g.logs.push_back(LogEntry {
            timestamp: now_hms(),
            level: level.to_string(),
            message,
        });
    }

    fn push_clipboard_history(&self, entry: ClipboardHistoryEntry) {
        let mut g = self.inner.write();
        if g.clipboard_history.len() >= 25 {
            g.clipboard_history.pop_back();
        }
        g.clipboard_history.push_front(entry);
    }

    fn refresh_beacon(&self) {
        let beacon = {
            let g = self.inner.read();
            DiscoveryBeacon {
                protocol_version: PROTOCOL_VERSION,
                device_id: g.config.device_id.clone(),
                device_name: g.config.device_name.clone(),
                os: OsKind::current(),
                role: g.role,
                port: g.config.port,
                fingerprint: g.local_fingerprint.clone(),
                screen_width: g.local_screen.virtual_width,
                screen_height: g.local_screen.virtual_height,
            }
        };
        if let Some(d) = self.discovery.read().as_ref() {
            d.update_beacon(beacon);
        }
    }

    fn local_identity(&self) -> (DeviceIdentity, ScreenInfo, String) {
        let g = self.inner.read();
        (
            DeviceIdentity {
                device_id: g.config.device_id.clone(),
                device_name: g.config.device_name.clone(),
                os: OsKind::current(),
                fingerprint: g.local_fingerprint.clone(),
            },
            g.local_screen.clone(),
            g.config.pin.clone(),
        )
    }

    fn bump_hot_version(&self) {
        self.hot_state_version.fetch_add(1, Ordering::Release);
    }

    fn sync_connected_edges(&self) {
        let g = self.inner.read();
        if let Some(cap) = &g.capture_handle {
            let edges = [
                g.topology.neighbor_of(HOST_NODE_ID, Edge::Left).is_some(),
                g.topology.neighbor_of(HOST_NODE_ID, Edge::Right).is_some(),
                g.topology.neighbor_of(HOST_NODE_ID, Edge::Top).is_some(),
                g.topology.neighbor_of(HOST_NODE_ID, Edge::Bottom).is_some(),
            ];
            cap.set_connected_edges(edges);
        }
    }

    /// Stop active Host or Client session cleanly.
    pub async fn stop(self: &Arc<Self>) {
        self.paused_atomic.store(false, Ordering::Release);
        self.bump_hot_version();
        *self.client_injector.write() = None;
        {
            let mut g = self.inner.write();
            if let Some(tx) = g.session_shutdown.take() {
                let _ = tx.send(true);
            }
            if let Some(cap) = g.capture_handle.take() {
                cap.stop();
            }
            if let Some(udp) = g.udp_host.take() {
                udp.stop();
            }
            for (_, peer) in g.peers.drain() {
                let _ = peer.shutdown_tx.send(true);
            }
            let host_screen = g.local_screen.clone();
            let saved_host_pos = g
                .config
                .peer_positions
                .get(HOST_NODE_ID)
                .copied()
                .unwrap_or(GridPos { x: 0, y: 0 });
            g.topology = TopologyMap::new_with_host_pos(host_screen, saved_host_pos);
            g.active_target = ActiveTarget::Local;
            g.outgoing_file_drag = None;
            g.incoming_file_drag = None;
            g.client_connected_host = None;
            g.client_host_device_id = None;
            g.client_is_focused = false;
            g.client_udp_active = false;
            g.client_topology_devices.clear();
            g.client_active_focus_id = None;
            g.client_control_tx = None;
            g.client_bulk_tx = None;
            g.client_status_message = "已停止".to_string();
            g.role = DeviceRole::Stopped;
            g.paused = false;
        }
        self.refresh_beacon();
        self.push_log("info", "已停止共享会话");
        self.emit_snapshot().await;
    }

    /// Start Host (主控端) mode: listen for encrypted client connections & capture local input edges.
    pub async fn start_host(self: &Arc<Self>) -> Result<(), String> {
        self.stop().await;

        let port = self.inner.read().config.port;
        let listener = TcpListener::bind(("0.0.0.0", port))
            .await
            .map_err(|e| format!("无法监听端口 {port}: {e}"))?;

        let (capture_handle, event_rx) =
            start_capture().map_err(|e| format!("无法启动本机输入捕获: {e}"))?;
        let capture_arc = Arc::new(capture_handle);

        // Bind encrypted UDP Fast-Lane on the same port number (UDP/TCP namespaces are independent).
        let rt_for_udp = tokio::runtime::Handle::current();
        let eng_for_udp = self.clone();
        let udp_host = match UdpFastHost::bind(port, move |peer_id| {
            let eng = eng_for_udp.clone();
            rt_for_udp.spawn(async move {
                let peer_name = eng
                    .inner
                    .read()
                    .peers
                    .get(&peer_id)
                    .map(|p| p.identity.device_name.clone())
                    .unwrap_or(peer_id);
                eng.push_log(
                    "info",
                    format!("已激活与 {peer_name} 的加密 UDP 超低延迟鼠标快车道"),
                );
                eng.emit_snapshot().await;
            });
        }) {
            Ok(h) => Some(Arc::new(h)),
            Err(err) => {
                self.push_log(
                    "warn",
                    format!("UDP 快车道绑定端口 {port} 失败（将自动使用 TCP 传输）: {err}"),
                );
                None
            }
        };

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let local_screen = get_screen_info();

        self.paused_atomic.store(false, Ordering::Release);
        self.bump_hot_version();
        {
            let mut g = self.inner.write();
            g.role = DeviceRole::Host;
            g.paused = false;
            g.local_screen = local_screen.clone();
            let saved_host_pos = g
                .config
                .peer_positions
                .get(HOST_NODE_ID)
                .copied()
                .unwrap_or(GridPos { x: 0, y: 0 });
            g.topology = TopologyMap::new_with_host_pos(local_screen, saved_host_pos);
            g.active_target = ActiveTarget::Local;
            g.capture_handle = Some(capture_arc.clone());
            g.udp_host = udp_host;
            g.session_shutdown = Some(shutdown_tx);
            g.config.preferred_role = DeviceRole::Host;
            let _ = g.config.save();
        }
        self.sync_connected_edges();
        self.refresh_beacon();
        self.push_log(
            "info",
            format!("已启动主控模式（端口 {port}，含加密 UDP 快车道与跨屏文件拖拽）"),
        );
        self.emit_snapshot().await;

        // 1. Spawn TCP listener loop
        let engine_net = self.clone();
        let mut net_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = net_shutdown.changed() => {
                        if *net_shutdown.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, peer_addr)) => {
                                let eng = engine_net.clone();
                                tokio::spawn(async move {
                                    eng.handle_incoming_connection(stream, peer_addr).await;
                                });
                            }
                            Err(err) => {
                                engine_net.push_log("error", format!("TCP accept 错误: {err}"));
                                tokio::time::sleep(Duration::from_millis(200)).await;
                            }
                        }
                    }
                }
            }
        });

        // 2. Spawn native capture consumer & lock-free coalesced edge-crossing router thread
        let engine_cap = self.clone();
        let cap_shutdown = shutdown_rx;
        let rt_handle = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("crosslink-host-router".to_string())
            .spawn(move || {
                let mut edge_dwell: Option<(Edge, Instant)> = None;
                let mut last_switch_time = Instant::now() - Duration::from_secs(5);
                let mut hot_remote: Option<HotRemoteState> = None;
                let mut pending_evt: Option<CapturedEvent> = None;

                loop {
                    if *cap_shutdown.borrow() {
                        break;
                    }
                    let evt = if let Some(p) = pending_evt.take() {
                        p
                    } else {
                        match event_rx.recv_timeout(Duration::from_millis(25)) {
                            Ok(e) => e,
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    };

                    // Coalesce consecutive queued MouseMoveRel deltas into a single ultra-low-latency packet.
                    let evt = match evt {
                        CapturedEvent::RemoteInput(InputEvent::MouseMoveRel { mut dx, mut dy }) => {
                            while let Ok(next) = event_rx.try_recv() {
                                match next {
                                    CapturedEvent::RemoteInput(InputEvent::MouseMoveRel {
                                        dx: ndx,
                                        dy: ndy,
                                    }) => {
                                        dx += ndx;
                                        dy += ndy;
                                    }
                                    other => {
                                        pending_evt = Some(other);
                                        break;
                                    }
                                }
                            }
                            CapturedEvent::RemoteInput(InputEvent::MouseMoveRel { dx, dy })
                        }
                        other => other,
                    };

                    engine_cap.process_host_captured_event(
                        evt,
                        &capture_arc,
                        &mut edge_dwell,
                        &mut last_switch_time,
                        &mut hot_remote,
                        &rt_handle,
                    );
                }
            })
            .map_err(|e| format!("无法启动事件路由线程: {e}"))?;

        Ok(())
    }

    async fn handle_incoming_connection(
        self: Arc<Self>,
        stream: tokio::net::TcpStream,
        peer_addr: std::net::SocketAddr,
    ) {
        let (server_id, server_screen, pin) = self.local_identity();
        let conn = match accept_handshake(stream, peer_addr, server_id, server_screen, &pin).await {
            Ok(c) => c,
            Err(err) => {
                self.push_log("warn", format!("来自 {peer_addr} 的连接握手失败: {err}"));
                self.emit_snapshot().await;
                return;
            }
        };

        let peer_id = conn.peer_identity.device_id.clone();
        let peer_name = conn.peer_identity.device_name.clone();

        match conn.channel {
            ChannelKind::ControlInput => {
                let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<ControlMessage>(1024);
                let (peer_shutdown_tx, mut peer_shutdown_rx) = watch::channel(false);

                {
                    let mut g = self.inner.write();
                    if g.role != DeviceRole::Host {
                        return;
                    }
                    let saved = g.config.peer_positions.get(&peer_id).copied();
                    let assigned =
                        g.topology
                            .upsert_client(peer_id.clone(), conn.peer_screen.clone(), saved);
                    g.config.peer_positions.insert(peer_id.clone(), assigned);
                    let _ = g.config.save();

                    let udp_peer = g
                        .udp_host
                        .as_ref()
                        .map(|h| h.register_peer(peer_id.clone(), conn.udp_keys));

                    if let Some(old) = g.peers.remove(&peer_id) {
                        if let (Some(ref h), Some(ref u)) = (&g.udp_host, &old.udp_peer) {
                            h.unregister_peer(&u.token);
                        }
                        let _ = old.shutdown_tx.send(true);
                    }
                    g.peers.insert(
                        peer_id.clone(),
                        PeerHandle {
                            identity: conn.peer_identity.clone(),
                            ip: peer_addr.ip().to_string(),
                            screen: conn.peer_screen.clone(),
                            rtt_ms: None,
                            control_tx: ctrl_tx.clone(),
                            bulk_tx: None,
                            udp_peer,
                            shutdown_tx: peer_shutdown_tx,
                        },
                    );
                }
                self.bump_hot_version();
                self.sync_connected_edges();

                self.push_log(
                    "info",
                    format!(
                        "被控设备已连接: {} ({}, {}x{})",
                        peer_name,
                        peer_addr.ip(),
                        conn.peer_screen.virtual_width,
                        conn.peer_screen.virtual_height
                    ),
                );
                self.broadcast_topology_sync();
                self.emit_snapshot().await;

                // Writer task with automatic MouseMoveRel delta coalescing (safety net when using TCP)
                let mut writer = conn.writer;
                let mut w_shutdown = peer_shutdown_rx.clone();
                tokio::spawn(async move {
                    let mut pending: Option<ControlMessage> = None;
                    loop {
                        let first = if let Some(m) = pending.take() {
                            m
                        } else {
                            tokio::select! {
                                _ = w_shutdown.changed() => {
                                    if *w_shutdown.borrow() { break; }
                                    continue;
                                }
                                msg = ctrl_rx.recv() => {
                                    match msg {
                                        Some(m) => m,
                                        None => break,
                                    }
                                }
                            }
                        };

                        let to_send = match first {
                            ControlMessage::Input(InputEvent::MouseMoveRel { mut dx, mut dy }) => {
                                while let Ok(next) = ctrl_rx.try_recv() {
                                    match next {
                                        ControlMessage::Input(InputEvent::MouseMoveRel {
                                            dx: ndx,
                                            dy: ndy,
                                        }) => {
                                            dx += ndx;
                                            dy += ndy;
                                        }
                                        other => {
                                            pending = Some(other);
                                            break;
                                        }
                                    }
                                }
                                ControlMessage::Input(InputEvent::MouseMoveRel { dx, dy })
                            }
                            other => other,
                        };

                        if writer.send(&to_send).await.is_err() {
                            break;
                        }
                    }
                });

                // Ping keepalive task
                let ping_tx = ctrl_tx.clone();
                let mut p_shutdown = peer_shutdown_rx.clone();
                tokio::spawn(async move {
                    let mut ticker = tokio::time::interval(Duration::from_secs(2));
                    loop {
                        tokio::select! {
                            _ = p_shutdown.changed() => {
                                if *p_shutdown.borrow() { break; }
                            }
                            _ = ticker.tick() => {
                                if ping_tx.send(ControlMessage::Ping { timestamp_ms: now_epoch_ms() }).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });

                // Reader loop
                let mut reader = conn.reader;
                loop {
                    tokio::select! {
                        _ = peer_shutdown_rx.changed() => {
                            if *peer_shutdown_rx.borrow() { break; }
                        }
                        res = reader.recv::<ControlMessage>() => {
                            match res {
                                Ok(msg) => {
                                    self.handle_host_incoming_control(&peer_id, &peer_name, msg).await;
                                }
                                Err(_) => break,
                            }
                        }
                    }
                }

                // Cleanup on disconnect
                self.remove_peer_and_recover_focus(&peer_id, &peer_name)
                    .await;
            }
            ChannelKind::BulkTransfer => {
                let (bulk_tx, mut bulk_rx) = mpsc::channel::<BulkSendJob>(32);
                {
                    let mut g = self.inner.write();
                    if let Some(peer) = g.peers.get_mut(&peer_id) {
                        peer.bulk_tx = Some(bulk_tx);
                    }
                }
                self.push_log("info", format!("文件传输通道已就绪: {peer_name}"));
                self.emit_snapshot().await;

                // Bulk sender task (Host -> Client)
                let eng_send = self.clone();
                let mut bulk_writer = conn.writer;
                let peer_name_send = peer_name.clone();
                tokio::spawn(async move {
                    while let Some(job) = bulk_rx.recv().await {
                        let res = match job {
                            BulkSendJob::Files {
                                transfer_id,
                                entries,
                                drop_behavior,
                            } => {
                                let eng_prog = eng_send.clone();
                                send_files(
                                    &mut bulk_writer,
                                    transfer_id,
                                    peer_name_send.clone(),
                                    &entries,
                                    drop_behavior,
                                    move |progress| {
                                        eng_prog.record_transfer_progress(progress);
                                    },
                                )
                                .await
                            }
                            BulkSendJob::ClipboardImage {
                                origin_device_id,
                                content_hash,
                                width,
                                height,
                                png_bytes,
                            } => {
                                send_clipboard_image_bulk(
                                    &mut bulk_writer,
                                    origin_device_id,
                                    content_hash,
                                    width,
                                    height,
                                    png_bytes,
                                )
                                .await
                            }
                        };
                        if let Err(err) = res {
                            eng_send.push_log("error", format!("向 {peer_name_send} 传输 Bulk 数据失败: {err}"));
                            break;
                        }
                    }
                });

                // Bulk receiver task (Client -> Host)
                let mut bulk_reader = conn.reader;
                loop {
                    let dest_dir = PathBuf::from(self.inner.read().config.receive_dir.clone());
                    let eng_prog = self.clone();
                    match receive_bulk_item(
                        &mut bulk_reader,
                        peer_name.clone(),
                        &dest_dir,
                        move |progress| {
                            eng_prog.record_transfer_progress(progress);
                        },
                    )
                    .await
                    {
                        Ok(BulkReceivedItem::Files {
                            transfer_id: _,
                            saved_paths,
                            drop_behavior,
                        }) => {
                            self.push_log(
                                "info",
                                format!("已接收来自 {peer_name} 的 {} 个文件", saved_paths.len()),
                            );
                            if matches!(
                                drop_behavior,
                                FileDropBehavior::SetClipboard | FileDropBehavior::CrossScreenDrop
                            ) && !saved_paths.is_empty()
                            {
                                let _ = self.clipboard.write_remote_files(&saved_paths);
                            }
                            self.emit_snapshot().await;
                        }
                        Ok(BulkReceivedItem::ClipboardImage {
                            origin_device_id,
                            content_hash,
                            width,
                            height,
                            png_bytes,
                        }) => {
                            self.apply_incoming_clipboard(
                                &peer_id,
                                &peer_name,
                                content_hash,
                                ClipboardPayload::ImagePng {
                                    width,
                                    height,
                                    data: png_bytes.clone(),
                                },
                                true,
                            )
                            .await;
                            // Relay large screenshot to all OTHER connected clients via Bulk channel.
                            let other_targets: Vec<(
                                Option<mpsc::Sender<BulkSendJob>>,
                                mpsc::Sender<ControlMessage>,
                            )> = {
                                let g = self.inner.read();
                                g.peers
                                    .iter()
                                    .filter(|(id, _)| id.as_str() != peer_id)
                                    .map(|(_, p)| (p.bulk_tx.clone(), p.control_tx.clone()))
                                    .collect()
                            };
                            let seq = self.clipboard_seq.fetch_add(1, Ordering::Relaxed);
                            for (btx, ctx) in other_targets {
                                if let Some(tx) = btx {
                                    let _ = tx
                                        .send(BulkSendJob::ClipboardImage {
                                            origin_device_id: origin_device_id.clone(),
                                            content_hash,
                                            width,
                                            height,
                                            png_bytes: png_bytes.clone(),
                                        })
                                        .await;
                                } else {
                                    let _ = ctx
                                        .send(ControlMessage::ClipboardSync {
                                            seq,
                                            origin_device_id: origin_device_id.clone(),
                                            content_hash,
                                            payload: ClipboardPayload::ImagePng {
                                                width,
                                                height,
                                                data: png_bytes.clone(),
                                            },
                                        })
                                        .await;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
        }
    }

    async fn handle_host_incoming_control(
        self: &Arc<Self>,
        peer_id: &str,
        peer_name: &str,
        msg: ControlMessage,
    ) {
        match msg {
            ControlMessage::ScreenUpdate(screen) => {
                {
                    let mut g = self.inner.write();
                    if let Some(p) = g.peers.get_mut(peer_id) {
                        p.screen = screen.clone();
                    }
                    g.topology.update_client_screen(peer_id, screen);
                }
                self.bump_hot_version();
                self.broadcast_topology_sync();
                self.emit_snapshot().await;
            }
            ControlMessage::Pong { timestamp_ms } => {
                let rtt = now_epoch_ms().saturating_sub(timestamp_ms);
                {
                    let mut g = self.inner.write();
                    if let Some(p) = g.peers.get_mut(peer_id) {
                        p.rtt_ms = Some(rtt);
                    }
                }
                self.emit_snapshot().await;
            }
            ControlMessage::ClipboardSync {
                seq,
                origin_device_id,
                content_hash,
                payload,
            } => {
                self.apply_incoming_clipboard(
                    peer_id,
                    peer_name,
                    content_hash,
                    payload.clone(),
                    true,
                )
                .await;

                // Relay clipboard to all OTHER connected clients.
                let other_senders: Vec<mpsc::Sender<ControlMessage>> = {
                    let g = self.inner.read();
                    g.peers
                        .iter()
                        .filter(|(id, _)| id.as_str() != peer_id)
                        .map(|(_, p)| p.control_tx.clone())
                        .collect()
                };
                for tx in other_senders {
                    let _ = tx
                        .send(ControlMessage::ClipboardSync {
                            seq,
                            origin_device_id: origin_device_id.clone(),
                            content_hash,
                            payload: payload.clone(),
                        })
                        .await;
                }
            }
            ControlMessage::RequestFileTransfer { transfer_id } => {
                let entries = self.inner.read().pending_offers.get(&transfer_id).cloned();
                let bulk_tx = self
                    .inner
                    .read()
                    .peers
                    .get(peer_id)
                    .and_then(|p| p.bulk_tx.clone());
                if let (Some(entries), Some(tx)) = (entries, bulk_tx) {
                    let _ = tx
                        .send(BulkSendJob::Files {
                            transfer_id,
                            entries,
                            drop_behavior: FileDropBehavior::SetClipboard,
                        })
                        .await;
                }
            }
            ControlMessage::RequestMoveDevice {
                device_id,
                grid_x,
                grid_y,
            } => {
                let _ = self
                    .set_peer_position(device_id, GridPos { x: grid_x, y: grid_y })
                    .await;
            }
            ControlMessage::Disconnect { reason } => {
                self.push_log("info", format!("{peer_name} 主动断开: {reason}"));
            }
            _ => {}
        }
    }

    async fn remove_peer_and_recover_focus(self: &Arc<Self>, peer_id: &str, peer_name: &str) {
        let mut need_recover = false;
        let (cap_opt, screen) = {
            let mut g = self.inner.write();
            if let Some(peer) = g.peers.remove(peer_id) {
                if let (Some(ref h), Some(ref u)) = (&g.udp_host, &peer.udp_peer) {
                    h.unregister_peer(&u.token);
                }
                let _ = peer.shutdown_tx.send(true);
            }
            g.topology.remove_client(peer_id);
            if g.outgoing_file_drag
                .as_ref()
                .map(|d| d.target_device_id.as_str() == peer_id)
                .unwrap_or(false)
            {
                g.outgoing_file_drag = None;
            }
            if matches!(&g.active_target, ActiveTarget::Remote { device_id, .. } if device_id == peer_id)
            {
                g.active_target = ActiveTarget::Local;
                need_recover = true;
            }
            (g.capture_handle.clone(), g.local_screen.clone())
        };
        self.bump_hot_version();
        self.sync_connected_edges();

        if need_recover {
            if let Some(cap) = cap_opt {
                let cx = screen.virtual_x + screen.virtual_width / 2;
                let cy = screen.virtual_y + screen.virtual_height / 2;
                cap.exit_remote_mode(cx, cy);
            }
            self.push_log("warn", format!("{peer_name} 断开，焦点已自动安全切回本机"));
        } else {
            self.push_log("info", format!("设备已断开: {peer_name}"));
        }
        self.broadcast_topology_sync();
        self.emit_snapshot().await;
    }

    fn process_host_captured_event(
        self: &Arc<Self>,
        evt: CapturedEvent,
        capture: &Arc<Box<dyn InputCaptureHandle>>,
        edge_dwell: &mut Option<(Edge, Instant)>,
        last_switch_time: &mut Instant,
        hot_remote: &mut Option<HotRemoteState>,
        rt: &tokio::runtime::Handle,
    ) {
        match evt {
            CapturedEvent::EmergencyRelease => {
                *hot_remote = None;
                self.bump_hot_version();
                let (prev_tx, cancelled_drag_id) = {
                    let mut g = self.inner.write();
                    let tx = match &g.active_target {
                        ActiveTarget::Remote { device_id, .. } => {
                            g.peers.get(device_id).map(|p| p.control_tx.clone())
                        }
                        ActiveTarget::Local => None,
                    };
                    let drag_id = g.outgoing_file_drag.take().map(|d| d.transfer_id);
                    g.active_target = ActiveTarget::Local;
                    (tx, drag_id)
                };
                let screen = self.inner.read().local_screen.clone();
                capture.exit_remote_mode(
                    screen.virtual_x + screen.virtual_width / 2,
                    screen.virtual_y + screen.virtual_height / 2,
                );
                if let Some(tx) = prev_tx {
                    if let Some(transfer_id) = cancelled_drag_id {
                        let _ = tx.try_send(ControlMessage::FileDragCancel { transfer_id });
                    }
                    let _ = tx.try_send(ControlMessage::Input(InputEvent::ReleaseAll));
                    let _ = tx.try_send(ControlMessage::Leave);
                }
                self.push_log("warn", "触发紧急解锁快捷键 (Ctrl+Alt+Esc)，焦点已返回本机");
                self.broadcast_topology_sync();
                rt.spawn({
                    let eng = self.clone();
                    async move {
                        eng.emit_snapshot().await;
                    }
                });
            }
            CapturedEvent::EdgeFileDragStart {
                edge,
                normalized_pos,
                paths,
            } => {
                if self.paused_atomic.load(Ordering::Relaxed) {
                    capture.set_remote_file_dragging(false);
                    return;
                }
                let Ok(entries) = collect_transfer_entries(&paths) else {
                    capture.set_remote_file_dragging(false);
                    return;
                };
                if entries.is_empty() {
                    capture.set_remote_file_dragging(false);
                    return;
                }

                let (offers, total_bytes) = build_file_offers(&entries);
                let file_count = entries.len() as u32;
                let names = offers
                    .iter()
                    .take(2)
                    .map(|f| f.relative_path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let summary = if offers.len() > 2 {
                    format!("{names} 等 {} 个文件", offers.len())
                } else {
                    names
                };
                let transfer_id = Uuid::new_v4().to_string();

                let setup = {
                    let mut g = self.inner.write();
                    if let Some(neighbor) = g.topology.neighbor_of(HOST_NODE_ID, edge) {
                        let target_id = neighbor.device_id.clone();
                        let host_screen = g.local_screen.clone();
                        if let Some(peer) = g.peers.get(&target_id) {
                            let peer_screen = peer.screen.clone();
                            let peer_name = peer.identity.device_name.clone();
                            let peer_os = peer.identity.os;
                            let ctrl_tx = peer.control_tx.clone();
                            let bulk_tx = peer.bulk_tx.clone();
                            let udp_peer = peer.udp_peer.clone();
                            let (cx, cy) =
                                edge_entry_coords(&peer_screen, edge.opposite(), normalized_pos);
                            let dead_zone = g.config.corner_dead_zone_px;
                            let swap_macos = g.config.swap_ctrl_meta_for_macos;

                            g.active_target = ActiveTarget::Remote {
                                device_id: target_id.clone(),
                                device_name: peer_name.clone(),
                                os: peer_os,
                                screen: peer_screen.clone(),
                                cursor_x: cx,
                                cursor_y: cy,
                            };
                            g.outgoing_file_drag = Some(OutgoingFileDrag {
                                transfer_id: transfer_id.clone(),
                                target_device_id: target_id.clone(),
                                target_device_name: peer_name.clone(),
                                file_count,
                                summary: summary.clone(),
                                total_bytes,
                                transferred_bytes: 0,
                            });
                            Some((
                                target_id,
                                peer_name,
                                peer_os,
                                peer_screen,
                                cx,
                                cy,
                                ctrl_tx,
                                bulk_tx,
                                udp_peer,
                                host_screen,
                                dead_zone,
                                swap_macos,
                            ))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };

                let Some((
                    target_id,
                    peer_name,
                    peer_os,
                    peer_screen,
                    cx,
                    cy,
                    ctrl_tx,
                    bulk_tx,
                    udp_peer,
                    host_screen,
                    _dead_zone,
                    swap_macos,
                )) = setup
                else {
                    capture.set_remote_file_dragging(false);
                    return;
                };

                let Some(bulk_tx) = bulk_tx else {
                    self.inner.write().outgoing_file_drag = None;
                    self.inner.write().active_target = ActiveTarget::Local;
                    capture.set_remote_file_dragging(false);
                    self.push_log(
                        "warn",
                        format!("跨屏拖拽失败：{peer_name} 的文件传输通道尚未就绪"),
                    );
                    return;
                };

                let ver = self.hot_state_version.fetch_add(1, Ordering::AcqRel) + 1;
                *hot_remote = Some(HotRemoteState {
                    version: ver,
                    device_id: target_id,
                    os: peer_os,
                    screen: peer_screen,
                    cursor_x: cx,
                    cursor_y: cy,
                    control_tx: ctrl_tx.clone(),
                    udp_peer,
                    swap_macos,
                });
                *edge_dwell = None;
                *last_switch_time = Instant::now();

                // Enter remote mode so the user smoothly glides across the remote screen while holding LButton.
                let anchor_x = host_screen.virtual_x + host_screen.virtual_width / 2;
                let anchor_y = host_screen.virtual_y + host_screen.virtual_height / 2;
                capture.enter_remote_mode(anchor_x, anchor_y);

                let _ = ctrl_tx.try_send(ControlMessage::FileDragStart {
                    transfer_id: transfer_id.clone(),
                    files: offers,
                    total_bytes,
                    edge: edge.opposite(),
                    normalized_pos,
                });

                self.record_transfer_progress(TransferProgress {
                    transfer_id: transfer_id.clone(),
                    peer_name: peer_name.clone(),
                    direction: TransferDirection::Send,
                    status: TransferStatus::InProgress,
                    current_file: entries[0].0.clone(),
                    completed_files: 0,
                    total_files: file_count,
                    transferred_bytes: 0,
                    total_bytes,
                    saved_paths: Vec::new(),
                    error: None,
                });

                // Immediately pre-stream files over BulkTransfer while the user moves to their drop target!
                let tid_send = transfer_id.clone();
                rt.spawn(async move {
                    let _ = bulk_tx
                        .send(BulkSendJob::Files {
                            transfer_id: tid_send,
                            entries,
                            drop_behavior: FileDropBehavior::CrossScreenDrop,
                        })
                        .await;
                });

                self.push_log(
                    "info",
                    format!("跨屏拖拽已触发：向 {peer_name} 拖入 {file_count} 个文件（松开鼠标即可放入）"),
                );
                self.broadcast_topology_sync();
                rt.spawn({
                    let eng = self.clone();
                    async move {
                        eng.emit_snapshot().await;
                    }
                });
            }
            CapturedEvent::EdgeFileDragDrop => {
                let drop_info = {
                    let mut g = self.inner.write();
                    g.outgoing_file_drag.take().map(|d| {
                        let tx = g
                            .peers
                            .get(&d.target_device_id)
                            .map(|p| p.control_tx.clone());
                        (d.transfer_id, d.target_device_name, tx)
                    })
                };
                if let Some((transfer_id, peer_name, Some(tx))) = drop_info {
                    let _ = tx.try_send(ControlMessage::FileDragDrop { transfer_id });
                    self.push_log(
                        "info",
                        format!("已释放鼠标，通知 {peer_name} 落盘跨屏拖入文件"),
                    );
                    rt.spawn({
                        let eng = self.clone();
                        async move {
                            eng.emit_snapshot().await;
                        }
                    });
                }
            }
            CapturedEvent::LocalMouseMove { x, y } => {
                if self.paused_atomic.load(Ordering::Relaxed)
                    || last_switch_time.elapsed() < Duration::from_millis(120)
                {
                    return;
                }
                let (host_screen, delay_ms, dead_zone) = {
                    let g = self.inner.read();
                    if g.paused || !matches!(g.active_target, ActiveTarget::Local) {
                        *edge_dwell = None;
                        return;
                    }
                    (
                        g.local_screen.clone(),
                        g.config.edge_switch_delay_ms,
                        g.config.corner_dead_zone_px,
                    )
                };

                let Some((edge, norm_pos)) = detect_edge_hit(&host_screen, x, y, dead_zone) else {
                    *edge_dwell = None;
                    return;
                };

                // Check dwell timer
                match *edge_dwell {
                    Some((e, since)) if e == edge => {
                        if since.elapsed() < Duration::from_millis(delay_ms) {
                            return;
                        }
                    }
                    _ => {
                        *edge_dwell = Some((edge, Instant::now()));
                        if delay_ms > 0 {
                            return;
                        }
                    }
                }

                // Look up neighbor across `edge`
                let target = {
                    let mut g = self.inner.write();
                    let Some(neighbor) = g.topology.neighbor_of(HOST_NODE_ID, edge) else {
                        return;
                    };
                    let target_id = neighbor.device_id.clone();
                    let Some(peer) = g.peers.get(&target_id) else {
                        return;
                    };
                    let peer_screen = peer.screen.clone();
                    let peer_name = peer.identity.device_name.clone();
                    let peer_os = peer.identity.os;
                    let tx = peer.control_tx.clone();
                    let udp_peer = peer.udp_peer.clone();
                    let swap_macos = g.config.swap_ctrl_meta_for_macos;
                    let (cx, cy) = edge_entry_coords(&peer_screen, edge.opposite(), norm_pos);

                    g.active_target = ActiveTarget::Remote {
                        device_id: target_id.clone(),
                        device_name: peer_name.clone(),
                        os: peer_os,
                        screen: peer_screen.clone(),
                        cursor_x: cx,
                        cursor_y: cy,
                    };
                    (
                        target_id,
                        peer_name,
                        peer_os,
                        peer_screen,
                        cx,
                        cy,
                        tx,
                        udp_peer,
                        swap_macos,
                    )
                };

                let ver = self.hot_state_version.fetch_add(1, Ordering::AcqRel) + 1;
                *hot_remote = Some(HotRemoteState {
                    version: ver,
                    device_id: target.0,
                    os: target.2,
                    screen: target.3,
                    cursor_x: target.4,
                    cursor_y: target.5,
                    control_tx: target.6.clone(),
                    udp_peer: target.7,
                    swap_macos: target.8,
                });

                *edge_dwell = None;
                *last_switch_time = Instant::now();

                let anchor_x = host_screen.virtual_x + host_screen.virtual_width / 2;
                let anchor_y = host_screen.virtual_y + host_screen.virtual_height / 2;
                let _ = target.6.try_send(ControlMessage::Enter {
                    edge: edge.opposite(),
                    normalized_pos: norm_pos,
                });
                capture.enter_remote_mode(anchor_x, anchor_y);
                debug!("Switched cursor focus to remote peer {}", target.1);
                self.broadcast_topology_sync();

                rt.spawn({
                    let eng = self.clone();
                    async move {
                        eng.emit_snapshot().await;
                    }
                });
            }
            CapturedEvent::RemoteInput(input_ev) => {
                if self.paused_atomic.load(Ordering::Relaxed) {
                    return;
                }

                // === ULTRA-LOW-LATENCY LOCK-FREE HOT PATH ===
                let cur_ver = self.hot_state_version.load(Ordering::Acquire);
                if let Some(hr) = hot_remote.as_mut() {
                    if hr.version == cur_ver {
                        match input_ev {
                            InputEvent::MouseMoveRel { dx, dy } => {
                                let nx = hr.cursor_x + dx;
                                let ny = hr.cursor_y + dy;
                                let min_x = hr.screen.virtual_x;
                                let min_y = hr.screen.virtual_y;
                                let max_x =
                                    hr.screen.virtual_x + (hr.screen.virtual_width - 1).max(1);
                                let max_y =
                                    hr.screen.virtual_y + (hr.screen.virtual_height - 1).max(1);

                                let inside = nx >= min_x && nx <= max_x && ny >= min_y && ny <= max_y;
                                if inside {
                                    hr.cursor_x = nx;
                                    hr.cursor_y = ny;
                                    // Prefer encrypted 41-byte UDP Fast-Lane (zero locks, zero allocs, zero Tokio hop)!
                                    let sent_udp = hr
                                        .udp_peer
                                        .as_ref()
                                        .map(|u| u.send_mouse_rel(dx, dy))
                                        .unwrap_or(false);
                                    if !sent_udp {
                                        let _ = hr.control_tx.try_send(ControlMessage::Input(
                                            InputEvent::MouseMoveRel { dx, dy },
                                        ));
                                    }
                                    return;
                                }
                                // Otherwise cursor hit/crossed an edge -> fall through to edge-switch slow path!
                            }
                            InputEvent::Key { code, pressed } => {
                                let should_swap = hr.swap_macos
                                    && ((OsKind::current() == OsKind::MacOS)
                                        != (hr.os == OsKind::MacOS));
                                let final_code = if should_swap {
                                    code.swap_ctrl_meta()
                                } else {
                                    code
                                };
                                let _ = hr.control_tx.try_send(ControlMessage::Input(
                                    InputEvent::Key {
                                        code: final_code,
                                        pressed,
                                    },
                                ));
                                return;
                            }
                            other => {
                                let _ = hr.control_tx.try_send(ControlMessage::Input(other));
                                return;
                            }
                        }
                    } else {
                        *hot_remote = None;
                    }
                }

                // === SLOW PATH: Edge Crossing / State Refresh ===
                let mut switch_action: Option<(
                    Option<mpsc::Sender<ControlMessage>>,
                    Option<String>,
                    Option<(mpsc::Sender<ControlMessage>, Edge, f32)>,
                    Option<(i32, i32)>,
                )> = None;
                let mut forward_packet: Option<(
                    mpsc::Sender<ControlMessage>,
                    Option<Arc<UdpPeerHandle>>,
                    InputEvent,
                )> = None;
                let mut refreshed_hot: Option<HotRemoteState> = None;

                {
                    let mut g = self.inner.write();
                    if g.paused {
                        return;
                    }
                    let dead_zone = g.config.corner_dead_zone_px;
                    let swap_macos = g.config.swap_ctrl_meta_for_macos;
                    let _ = dead_zone;
                    let host_screen = g.local_screen.clone();

                    // Sync hot_remote cursor coords back into g.active_target before edge checks.
                    if let (
                        Some(hr),
                        ActiveTarget::Remote {
                            device_id,
                            cursor_x,
                            cursor_y,
                            ..
                        },
                    ) = (hot_remote.as_ref(), &mut g.active_target)
                    {
                        if hr.device_id == *device_id {
                            *cursor_x = hr.cursor_x;
                            *cursor_y = hr.cursor_y;
                        }
                    }

                    let ActiveTarget::Remote {
                        device_id,
                        os,
                        screen,
                        cursor_x,
                        cursor_y,
                        ..
                    } = g.active_target.clone()
                    else {
                        *hot_remote = None;
                        return;
                    };

                    let Some((cur_tx, cur_udp)) = g
                        .peers
                        .get(&device_id)
                        .map(|p| (p.control_tx.clone(), p.udp_peer.clone()))
                    else {
                        *hot_remote = None;
                        return;
                    };

                    match input_ev {
                        InputEvent::MouseMoveRel { dx, dy } => {
                            let nx = cursor_x + dx;
                            let ny = cursor_y + dy;
                            let min_x = screen.virtual_x;
                            let min_y = screen.virtual_y;
                            let max_x = screen.virtual_x + (screen.virtual_width - 1).max(1);
                            let max_y = screen.virtual_y + (screen.virtual_height - 1).max(1);

                            let crossed = if nx < min_x
                                && ny >= min_y + dead_zone
                                && ny <= max_y - dead_zone
                            {
                                let t = ((ny - min_y) as f32 / screen.virtual_height.max(1) as f32)
                                    .clamp(0.0, 1.0);
                                Some((Edge::Left, t))
                            } else if nx > max_x
                                && ny >= min_y + dead_zone
                                && ny <= max_y - dead_zone
                            {
                                let t = ((ny - min_y) as f32 / screen.virtual_height.max(1) as f32)
                                    .clamp(0.0, 1.0);
                                Some((Edge::Right, t))
                            } else if ny < min_y
                                && nx >= min_x + dead_zone
                                && nx <= max_x - dead_zone
                            {
                                let t = ((nx - min_x) as f32 / screen.virtual_width.max(1) as f32)
                                    .clamp(0.0, 1.0);
                                Some((Edge::Top, t))
                            } else if ny > max_y
                                && nx >= min_x + dead_zone
                                && nx <= max_x - dead_zone
                            {
                                let t = ((nx - min_x) as f32 / screen.virtual_width.max(1) as f32)
                                    .clamp(0.0, 1.0);
                                Some((Edge::Bottom, t))
                            } else {
                                None
                            };

                            if let Some((out_edge, norm_pos)) = crossed {
                                if let Some(neighbor) = g.topology.neighbor_of(&device_id, out_edge)
                                {
                                    let next_id = neighbor.device_id.clone();
                                    let cancelled_drag =
                                        g.outgoing_file_drag.take().map(|d| d.transfer_id);
                                    if next_id == HOST_NODE_ID {
                                        let ret = reentry_coords(
                                            &host_screen,
                                            out_edge.opposite(),
                                            norm_pos,
                                        );
                                        g.active_target = ActiveTarget::Local;
                                        switch_action = Some((
                                            Some(cur_tx.clone()),
                                            cancelled_drag,
                                            None,
                                            Some(ret),
                                        ));
                                    } else if let Some(next_peer) = g.peers.get(&next_id) {
                                        let next_screen = next_peer.screen.clone();
                                        let next_name = next_peer.identity.device_name.clone();
                                        let next_os = next_peer.identity.os;
                                        let next_tx = next_peer.control_tx.clone();
                                        let next_udp = next_peer.udp_peer.clone();
                                        let (ecx, ecy) = edge_entry_coords(
                                            &next_screen,
                                            out_edge.opposite(),
                                            norm_pos,
                                        );
                                        g.active_target = ActiveTarget::Remote {
                                            device_id: next_id.clone(),
                                            device_name: next_name,
                                            os: next_os,
                                            screen: next_screen.clone(),
                                            cursor_x: ecx,
                                            cursor_y: ecy,
                                        };
                                        refreshed_hot = Some(HotRemoteState {
                                            version: 0, // populated below
                                            device_id: next_id,
                                            os: next_os,
                                            screen: next_screen,
                                            cursor_x: ecx,
                                            cursor_y: ecy,
                                            control_tx: next_tx.clone(),
                                            udp_peer: next_udp,
                                            swap_macos,
                                        });
                                        switch_action = Some((
                                            Some(cur_tx.clone()),
                                            cancelled_drag,
                                            Some((next_tx, out_edge.opposite(), norm_pos)),
                                            None,
                                        ));
                                    }
                                }
                            }

                            if switch_action.is_none() {
                                let clamped_x = nx.clamp(min_x, max_x);
                                let clamped_y = ny.clamp(min_y, max_y);
                                if let ActiveTarget::Remote {
                                    cursor_x: cx,
                                    cursor_y: cy,
                                    ..
                                } = &mut g.active_target
                                {
                                    *cx = clamped_x;
                                    *cy = clamped_y;
                                }
                                refreshed_hot = Some(HotRemoteState {
                                    version: self.hot_state_version.load(Ordering::Acquire),
                                    device_id,
                                    os,
                                    screen,
                                    cursor_x: clamped_x,
                                    cursor_y: clamped_y,
                                    control_tx: cur_tx.clone(),
                                    udp_peer: cur_udp.clone(),
                                    swap_macos,
                                });
                                forward_packet = Some((
                                    cur_tx,
                                    cur_udp,
                                    InputEvent::MouseMoveRel { dx, dy },
                                ));
                            }
                        }
                        InputEvent::Key { code, pressed } => {
                            let should_swap = swap_macos
                                && ((OsKind::current() == OsKind::MacOS) != (os == OsKind::MacOS));
                            let final_code = if should_swap {
                                code.swap_ctrl_meta()
                            } else {
                                code
                            };
                            refreshed_hot = Some(HotRemoteState {
                                version: self.hot_state_version.load(Ordering::Acquire),
                                device_id,
                                os,
                                screen,
                                cursor_x,
                                cursor_y,
                                control_tx: cur_tx.clone(),
                                udp_peer: cur_udp,
                                swap_macos,
                            });
                            forward_packet = Some((
                                cur_tx,
                                None,
                                InputEvent::Key {
                                    code: final_code,
                                    pressed,
                                },
                            ));
                        }
                        other => {
                            refreshed_hot = Some(HotRemoteState {
                                version: self.hot_state_version.load(Ordering::Acquire),
                                device_id,
                                os,
                                screen,
                                cursor_x,
                                cursor_y,
                                control_tx: cur_tx.clone(),
                                udp_peer: cur_udp,
                                swap_macos,
                            });
                            forward_packet = Some((cur_tx, None, other));
                        }
                    }
                }

                if let Some((leave_tx, cancelled_drag, enter_next, return_local)) = switch_action {
                    let ver = self.hot_state_version.fetch_add(1, Ordering::AcqRel) + 1;
                    if let Some(mut hr) = refreshed_hot {
                        hr.version = ver;
                        *hot_remote = Some(hr);
                    } else {
                        *hot_remote = None;
                    }
                    *last_switch_time = Instant::now();
                    if let Some(tx) = leave_tx {
                        if let Some(transfer_id) = cancelled_drag {
                            capture.set_remote_file_dragging(false);
                            let _ = tx.try_send(ControlMessage::FileDragCancel { transfer_id });
                        }
                        let _ = tx.try_send(ControlMessage::Leave);
                    }
                    if let Some((rx, ry)) = return_local {
                        capture.exit_remote_mode(rx, ry);
                    }
                    if let Some((next_tx, edge, norm_pos)) = enter_next {
                        let _ = next_tx.try_send(ControlMessage::Enter {
                            edge,
                            normalized_pos: norm_pos,
                        });
                    }
                    self.broadcast_topology_sync();
                    rt.spawn({
                        let eng = self.clone();
                        async move {
                            eng.emit_snapshot().await;
                        }
                    });
                } else {
                    if let Some(hr) = refreshed_hot {
                        *hot_remote = Some(hr);
                    }
                    if let Some((tx, udp_opt, ev)) = forward_packet {
                        if let InputEvent::MouseMoveRel { dx, dy } = ev {
                            let sent_udp = udp_opt
                                .as_ref()
                                .map(|u| u.send_mouse_rel(dx, dy))
                                .unwrap_or(false);
                            if !sent_udp {
                                let _ = tx.try_send(ControlMessage::Input(ev));
                            }
                        } else {
                            let _ = tx.try_send(ControlMessage::Input(ev));
                        }
                    }
                }
            }
        }
    }

    /// Start Client (被控端) mode: connect to a remote Host and inject received input events.
    pub async fn start_client(
        self: &Arc<Self>,
        host_addr: String,
        pin: String,
    ) -> Result<(), String> {
        self.stop().await;

        let trimmed_addr = host_addr.trim();
        let host_addr = if trimmed_addr.contains(':') {
            trimmed_addr.to_string()
        } else {
            format!("{trimmed_addr}:{}", self.inner.read().config.port)
        };

        let injector =
            create_injector().map_err(|e| format!("无法初始化本机输入注入器: {e}"))?;
        let injector_arc: Arc<Box<dyn InputInjector>> = Arc::new(injector);
        *self.client_injector.write() = Some(injector_arc.clone());

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let local_screen = get_screen_info();

        self.paused_atomic.store(false, Ordering::Release);
        {
            let mut g = self.inner.write();
            g.role = DeviceRole::Client;
            g.paused = false;
            g.local_screen = local_screen;
            g.client_udp_active = false;
            g.incoming_file_drag = None;
            g.client_status_message = format!("正在连接 {host_addr} ...");
            g.session_shutdown = Some(shutdown_tx);
            g.config.last_host_addr = host_addr.clone();
            g.config.pin = pin.clone();
            g.config.preferred_role = DeviceRole::Client;
            let _ = g.config.save();
        }
        self.refresh_beacon();
        self.push_log("info", format!("启动被控模式，目标主控端: {host_addr}"));
        self.emit_snapshot().await;

        let eng = self.clone();
        tokio::spawn(async move {
            loop {
                if *shutdown_rx.borrow() {
                    break;
                }

                let (client_id, client_screen, _) = eng.local_identity();
                match connect_handshake(
                    &host_addr,
                    ChannelKind::ControlInput,
                    client_id.clone(),
                    client_screen.clone(),
                    &pin,
                )
                .await
                {
                    Ok(conn) => {
                        let host_name = conn.peer_identity.device_name.clone();
                        let host_id = conn.peer_identity.device_id.clone();
                        let host_udp_addr = conn.peer_addr;
                        let udp_keys = conn.udp_keys;

                        let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<ControlMessage>(512);
                        let (bulk_tx, mut bulk_rx) = mpsc::channel::<BulkSendJob>(32);
                        let (conn_stop_tx, conn_stop_rx) = watch::channel(false);

                        // Launch zero-hop encrypted UDP Fast-Lane receiver on its own OS thread.
                        let udp_inj = injector_arc.clone();
                        let udp_paused = eng.paused_atomic.clone();
                        let udp_eng_ready = eng.clone();
                        let udp_rt = tokio::runtime::Handle::current();
                        let udp_client = UdpFastClient::start(
                            host_udp_addr,
                            udp_keys,
                            move |dx, dy| {
                                if !udp_paused.load(Ordering::Relaxed) {
                                    let _ = udp_inj.inject(InputEvent::MouseMoveRel { dx, dy }, false);
                                }
                            },
                            move || {
                                let e = udp_eng_ready.clone();
                                udp_rt.spawn(async move {
                                    e.inner.write().client_udp_active = true;
                                    e.push_log("info", "已激活加密 UDP 超低延迟鼠标快车道");
                                    e.emit_snapshot().await;
                                });
                            },
                        )
                        .ok();

                        {
                            let mut g = eng.inner.write();
                            g.client_connected_host = Some(host_name.clone());
                            g.client_host_device_id = Some(host_id.clone());
                            g.client_status_message = format!("已连接到 {host_name}");
                            g.client_control_tx = Some(ctrl_tx.clone());
                            g.client_bulk_tx = Some(bulk_tx);
                            g.client_udp_active = udp_client
                                .as_ref()
                                .map(|u| u.is_active())
                                .unwrap_or(false);
                        }
                        eng.push_log("info", format!("已加密连接主控端: {host_name} ({host_addr})"));
                        eng.emit_snapshot().await;

                        // Open paired BulkTransfer channel to Host (enables bidirectional file transfer & cross-screen drop)
                        let eng_bulk = eng.clone();
                        let bulk_host_addr = host_addr.clone();
                        let bulk_pin = pin.clone();
                        let bulk_host_name = host_name.clone();
                        let bulk_host_id = host_id.clone();
                        let mut bulk_stop = conn_stop_rx.clone();
                        tokio::spawn(async move {
                            match connect_handshake(
                                &bulk_host_addr,
                                ChannelKind::BulkTransfer,
                                client_id,
                                client_screen,
                                &bulk_pin,
                            )
                            .await
                            {
                                Ok(bulk_conn) => {
                                    let mut b_writer = bulk_conn.writer;
                                    let mut b_reader = bulk_conn.reader;
                                    let eng_tx = eng_bulk.clone();
                                    let name_tx = bulk_host_name.clone();
                                    let mut stop_tx = bulk_stop.clone();

                                    tokio::spawn(async move {
                                        loop {
                                            tokio::select! {
                                                _ = stop_tx.changed() => {
                                                    if *stop_tx.borrow() { break; }
                                                }
                                                job = bulk_rx.recv() => {
                                                    let Some(job) = job else { break; };
                                                    let res = match job {
                                                        BulkSendJob::Files {
                                                            transfer_id,
                                                            entries,
                                                            drop_behavior,
                                                        } => {
                                                            let prog_eng = eng_tx.clone();
                                                            send_files(
                                                                &mut b_writer,
                                                                transfer_id,
                                                                name_tx.clone(),
                                                                &entries,
                                                                drop_behavior,
                                                                move |p| prog_eng.record_transfer_progress(p),
                                                            ).await
                                                        }
                                                        BulkSendJob::ClipboardImage {
                                                            origin_device_id,
                                                            content_hash,
                                                            width,
                                                            height,
                                                            png_bytes,
                                                        } => {
                                                            send_clipboard_image_bulk(
                                                                &mut b_writer,
                                                                origin_device_id,
                                                                content_hash,
                                                                width,
                                                                height,
                                                                png_bytes,
                                                            ).await
                                                        }
                                                    };
                                                    if res.is_err() {
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                    });

                                    loop {
                                        let dest_dir = PathBuf::from(
                                            eng_bulk.inner.read().config.receive_dir.clone(),
                                        );
                                        let prog_eng = eng_bulk.clone();
                                        let recv_fut = receive_bulk_item(
                                            &mut b_reader,
                                            bulk_host_name.clone(),
                                            &dest_dir,
                                            move |p| prog_eng.record_transfer_progress(p),
                                        );
                                        tokio::select! {
                                            _ = bulk_stop.changed() => {
                                                if *bulk_stop.borrow() { break; }
                                            }
                                            res = recv_fut => {
                                                match res {
                                                    Ok(BulkReceivedItem::Files {
                                                        transfer_id,
                                                        saved_paths,
                                                        drop_behavior,
                                                    }) => {
                                                        match drop_behavior {
                                                            FileDropBehavior::CrossScreenDrop => {
                                                                eng_bulk
                                                                    .on_cross_screen_drag_files_ready(
                                                                        transfer_id,
                                                                        dest_dir,
                                                                        saved_paths,
                                                                    )
                                                                    .await;
                                                            }
                                                            FileDropBehavior::SetClipboard => {
                                                                eng_bulk.push_log(
                                                                    "info",
                                                                    format!("已接收来自 {bulk_host_name} 的 {} 个文件", saved_paths.len()),
                                                                );
                                                                if !saved_paths.is_empty() {
                                                                    let _ = eng_bulk.clipboard.write_remote_files(&saved_paths);
                                                                }
                                                                eng_bulk.emit_snapshot().await;
                                                            }
                                                            FileDropBehavior::SaveOnly => {
                                                                eng_bulk.push_log(
                                                                    "info",
                                                                    format!("已接收来自 {bulk_host_name} 的 {} 个文件", saved_paths.len()),
                                                                );
                                                                eng_bulk.emit_snapshot().await;
                                                            }
                                                        }
                                                    }
                                                    Ok(BulkReceivedItem::ClipboardImage {
                                                        origin_device_id: _,
                                                        content_hash,
                                                        width,
                                                        height,
                                                        png_bytes,
                                                    }) => {
                                                        eng_bulk
                                                            .apply_incoming_clipboard(
                                                                &bulk_host_id,
                                                                &bulk_host_name,
                                                                content_hash,
                                                                ClipboardPayload::ImagePng {
                                                                    width,
                                                                    height,
                                                                    data: png_bytes,
                                                                },
                                                                false,
                                                            )
                                                            .await;
                                                    }
                                                    Err(_) => break,
                                                }
                                            }
                                        }
                                    }
                                }
                                Err(err) => {
                                    eng_bulk.push_log(
                                        "warn",
                                        format!("文件传输通道连接失败: {err}"),
                                    );
                                }
                            }
                        });

                        // Control writer task
                        let mut writer = conn.writer;
                        let mut w_stop = conn_stop_rx.clone();
                        tokio::spawn(async move {
                            loop {
                                tokio::select! {
                                    _ = w_stop.changed() => {
                                        if *w_stop.borrow() { break; }
                                    }
                                    msg = ctrl_rx.recv() => {
                                        match msg {
                                            Some(m) => {
                                                if writer.send(&m).await.is_err() { break; }
                                            }
                                            None => break,
                                        }
                                    }
                                }
                            }
                        });

                        // Control reader loop
                        let mut reader = conn.reader;
                        loop {
                            tokio::select! {
                                _ = shutdown_rx.changed() => {
                                    if *shutdown_rx.borrow() { break; }
                                }
                                res = reader.recv::<ControlMessage>() => {
                                    match res {
                                        Ok(msg) => {
                                            eng.handle_client_incoming_control(
                                                &host_id,
                                                &host_name,
                                                msg,
                                                &ctrl_tx,
                                                &injector_arc,
                                            ).await;
                                        }
                                        Err(_) => break,
                                    }
                                }
                            }
                        }

                        if let Some(u) = udp_client {
                            u.stop();
                        }
                        let _ = conn_stop_tx.send(true);
                        let _ = injector_arc.release_all();
                        {
                            let mut g = eng.inner.write();
                            g.client_connected_host = None;
                            g.client_is_focused = false;
                            g.client_udp_active = false;
                            g.incoming_file_drag = None;
                            g.client_topology_devices.clear();
                            g.client_active_focus_id = None;
                            g.client_control_tx = None;
                            g.client_bulk_tx = None;
                            if g.role == DeviceRole::Client {
                                g.client_status_message = "连接已断开，3 秒后重试...".to_string();
                            }
                        }
                        eng.push_log("warn", "与主控端断开连接");
                        eng.emit_snapshot().await;
                    }
                    Err(err) => {
                        {
                            let mut g = eng.inner.write();
                            if g.role != DeviceRole::Client {
                                break;
                            }
                            g.client_status_message = format!("连接失败: {err}（3 秒后重试）");
                        }
                        eng.push_log("warn", format!("连接 {host_addr} 失败: {err}"));
                        eng.emit_snapshot().await;
                    }
                }

                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() { break; }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                }
            }
        });

        Ok(())
    }

    async fn handle_client_incoming_control(
        self: &Arc<Self>,
        host_id: &str,
        host_name: &str,
        msg: ControlMessage,
        reply_tx: &mpsc::Sender<ControlMessage>,
        injector: &Arc<Box<dyn crosslink_input::InputInjector>>,
    ) {
        match msg {
            ControlMessage::TopologySync {
                devices,
                active_focus_device_id,
            } => {
                {
                    let mut g = self.inner.write();
                    g.client_is_focused = active_focus_device_id == g.config.device_id;
                    g.client_topology_devices = devices;
                    g.client_active_focus_id = Some(active_focus_device_id);
                }
                self.emit_snapshot().await;
            }
            ControlMessage::Enter {
                edge,
                normalized_pos,
            } => {
                if self.inner.read().paused {
                    return;
                }
                let _ = injector.warp_to_edge(edge, normalized_pos);
                self.inner.write().client_is_focused = true;
                self.emit_snapshot().await;
            }
            ControlMessage::Leave => {
                let _ = injector.release_all();
                self.inner.write().client_is_focused = false;
                self.emit_snapshot().await;
            }
            ControlMessage::Input(ev) => {
                if self.inner.read().paused {
                    return;
                }
                let _ = injector.inject(ev, false);
            }
            ControlMessage::Ping { timestamp_ms } => {
                let _ = reply_tx
                    .try_send(ControlMessage::Pong { timestamp_ms });
            }
            ControlMessage::ClipboardSync {
                content_hash,
                payload,
                ..
            } => {
                self.apply_incoming_clipboard(host_id, host_name, content_hash, payload, false)
                    .await;
            }
            ControlMessage::FileDragStart {
                transfer_id,
                files,
                total_bytes,
                edge,
                normalized_pos,
            } => {
                if self.paused_atomic.load(Ordering::Relaxed) {
                    return;
                }
                let _ = injector.warp_to_edge(edge, normalized_pos);
                let file_count = files.len() as u32;
                let names = files
                    .iter()
                    .take(2)
                    .map(|f| f.relative_path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let summary = if files.len() > 2 {
                    format!("{names} 等 {} 个文件", files.len())
                } else {
                    names
                };
                {
                    let mut g = self.inner.write();
                    g.client_is_focused = true;
                    g.incoming_file_drag = Some(IncomingFileDrag {
                        transfer_id,
                        host_name: host_name.to_string(),
                        file_count,
                        summary: summary.clone(),
                        total_bytes,
                        transferred_bytes: 0,
                        dropped: false,
                        cancelled: false,
                        saved_paths: None,
                    });
                }
                self.push_log(
                    "info",
                    format!("正在跨屏拖入 {file_count} 个文件（{summary}），松开鼠标即可落盘"),
                );
                self.emit_snapshot().await;
            }
            ControlMessage::FileDragDrop { transfer_id } => {
                let ready_delivery = {
                    let mut g = self.inner.write();
                    if let Some(ref mut drag) = g.incoming_file_drag {
                        if drag.transfer_id == transfer_id {
                            drag.dropped = true;
                            if let Some(paths) = drag.saved_paths.take() {
                                g.incoming_file_drag = None;
                                Some(paths)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some((dest_dir, saved_paths)) = ready_delivery {
                    self.deliver_cross_screen_drop(dest_dir, saved_paths, Some(injector.clone()))
                        .await;
                } else {
                    self.push_log("info", "已松开鼠标，等待文件传输完成后自动落盘...");
                    self.emit_snapshot().await;
                }
            }
            ControlMessage::FileDragCancel { transfer_id } => {
                let cleared = {
                    let mut g = self.inner.write();
                    if g.incoming_file_drag
                        .as_ref()
                        .map(|d| d.transfer_id == transfer_id)
                        .unwrap_or(false)
                    {
                        g.incoming_file_drag = None;
                        true
                    } else {
                        false
                    }
                };
                if cleared {
                    self.push_log("info", "已取消跨屏文件拖拽");
                    self.emit_snapshot().await;
                }
            }
            ControlMessage::RequestFileTransfer { transfer_id } => {
                let entries = self.inner.read().pending_offers.get(&transfer_id).cloned();
                let bulk_tx = self.inner.read().client_bulk_tx.clone();
                if let (Some(entries), Some(tx)) = (entries, bulk_tx) {
                    let _ = tx
                        .send(BulkSendJob::Files {
                            transfer_id,
                            entries,
                            drop_behavior: FileDropBehavior::SetClipboard,
                        })
                        .await;
                }
            }
            _ => {}
        }
    }

    async fn on_cross_screen_drag_files_ready(
        self: &Arc<Self>,
        transfer_id: String,
        dest_dir: PathBuf,
        saved_paths: Vec<PathBuf>,
    ) {
        let should_deliver_now = {
            let mut g = self.inner.write();
            if let Some(ref mut drag) = g.incoming_file_drag {
                if drag.transfer_id == transfer_id {
                    if drag.cancelled {
                        g.incoming_file_drag = None;
                        return;
                    }
                    if drag.dropped {
                        g.incoming_file_drag = None;
                        true
                    } else {
                        // Fast LAN transfer completed BEFORE user released left mouse button:
                        // hold paths until `FileDragDrop` arrives!
                        drag.saved_paths = Some((dest_dir.clone(), saved_paths.clone()));
                        false
                    }
                } else {
                    false
                }
            } else {
                // Fallback: if drag metadata already cleared, still put onto clipboard safely.
                if !saved_paths.is_empty() {
                    let _ = self.clipboard.write_remote_files(&saved_paths);
                }
                self.push_log(
                    "info",
                    format!("已接收跨屏拖入的 {} 个文件（已存入接收目录与剪贴板）", saved_paths.len()),
                );
                false
            }
        };

        if should_deliver_now {
            let inj = self.client_injector.read().clone();
            self.deliver_cross_screen_drop(dest_dir, saved_paths, inj)
                .await;
        } else {
            self.emit_snapshot().await;
        }
    }

    async fn deliver_cross_screen_drop(
        self: &Arc<Self>,
        dest_dir: PathBuf,
        saved_paths: Vec<PathBuf>,
        injector: Option<Arc<Box<dyn InputInjector>>>,
    ) {
        if saved_paths.is_empty() {
            self.emit_snapshot().await;
            return;
        }
        let top_paths = resolve_top_level_paths(&dest_dir, &saved_paths);
        let cb = self.clipboard.clone();

        let outcome = tokio::task::spawn_blocking(move || -> Result<String, String> {
            let over_desktop = is_cursor_over_desktop();
            if over_desktop {
                if let Some(desktop) = dirs::desktop_dir() {
                    let mut placed = 0usize;
                    for src in &top_paths {
                        if copy_entry_to_desktop(src, &desktop).is_ok() {
                            placed += 1;
                        }
                    }
                    if placed > 0 {
                        let _ = cb.write_remote_files(&top_paths);
                        return Ok(format!(
                            "跨屏拖放成功：已直接放入桌面（共 {placed} 项，同时备份于接收目录）"
                        ));
                    }
                }
            }

            // Cursor is over an app/Finder/Explorer window -> write native OS file clipboard & paste!
            cb.write_remote_files(&top_paths)
                .map_err(|e| format!("写入系统文件剪贴板失败: {e}"))?;
            focus_window_under_cursor();
            std::thread::sleep(Duration::from_millis(45));

            if let Some(inj) = injector {
                let mod_key = if OsKind::current() == OsKind::MacOS {
                    KeyCode::MetaLeft
                } else {
                    KeyCode::ControlLeft
                };
                let _ = inj.inject(
                    InputEvent::Key {
                        code: mod_key,
                        pressed: true,
                    },
                    false,
                );
                let _ = inj.inject(
                    InputEvent::Key {
                        code: KeyCode::KeyV,
                        pressed: true,
                    },
                    false,
                );
                std::thread::sleep(Duration::from_millis(20));
                let _ = inj.inject(
                    InputEvent::Key {
                        code: KeyCode::KeyV,
                        pressed: false,
                    },
                    false,
                );
                let _ = inj.inject(
                    InputEvent::Key {
                        code: mod_key,
                        pressed: false,
                    },
                    false,
                );
            }

            Ok(format!(
                "跨屏拖放成功：已自动粘贴至当前窗口（共 {} 项，同时备份于接收目录）",
                top_paths.len()
            ))
        })
        .await;

        match outcome {
            Ok(Ok(msg)) => self.push_log("info", msg),
            Ok(Err(err)) => self.push_log("warn", format!("跨屏拖放落盘提示: {err}")),
            Err(err) => self.push_log("warn", format!("跨屏拖放任务异常: {err}")),
        }
        self.emit_snapshot().await;
    }

    async fn apply_incoming_clipboard(
        self: &Arc<Self>,
        sender_id: &str,
        sender_name: &str,
        content_hash: [u8; 32],
        payload: ClipboardPayload,
        is_host_side: bool,
    ) {
        let cfg = self.inner.read().config.clone();
        match payload {
            ClipboardPayload::Text(text) => {
                if !cfg.clipboard_sync_text {
                    return;
                }
                let size_bytes = text.len() as u64;
                let preview: String = text.chars().take(80).collect();
                if let Err(err) = self.clipboard.write_remote_text(&text, content_hash) {
                    self.push_log("warn", format!("写入剪贴板文本失败: {err}"));
                } else {
                    self.push_clipboard_history(ClipboardHistoryEntry {
                        id: Uuid::new_v4().to_string(),
                        timestamp: now_hms(),
                        source_device: sender_name.to_string(),
                        kind: ClipboardEntryKind::Text,
                        summary: preview,
                        size_bytes,
                        transfer_id: None,
                    });
                    self.emit_snapshot().await;
                }
            }
            ClipboardPayload::ImagePng {
                width,
                height,
                data,
            } => {
                if !cfg.clipboard_sync_image {
                    return;
                }
                let size_bytes = data.len() as u64;
                if let Err(err) = self.clipboard.write_remote_image_png(&data, content_hash) {
                    self.push_log("warn", format!("写入剪贴板图片失败: {err}"));
                } else {
                    self.push_clipboard_history(ClipboardHistoryEntry {
                        id: Uuid::new_v4().to_string(),
                        timestamp: now_hms(),
                        source_device: sender_name.to_string(),
                        kind: ClipboardEntryKind::Image,
                        summary: format!("图片 {width}×{height}"),
                        size_bytes,
                        transfer_id: None,
                    });
                    self.emit_snapshot().await;
                }
            }
            ClipboardPayload::FileOffer {
                transfer_id,
                files,
                total_bytes,
            } => {
                if !cfg.clipboard_sync_files {
                    return;
                }
                let names = files
                    .iter()
                    .take(3)
                    .map(|f| f.relative_path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let summary = if files.len() > 3 {
                    format!("{names} 等 {} 个文件", files.len())
                } else {
                    names
                };
                self.push_clipboard_history(ClipboardHistoryEntry {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_hms(),
                    source_device: sender_name.to_string(),
                    kind: ClipboardEntryKind::Files,
                    summary,
                    size_bytes: total_bytes,
                    transfer_id: Some(transfer_id.clone()),
                });

                let max_bytes = cfg.max_auto_file_mb.saturating_mul(1024 * 1024);
                if cfg.auto_accept_clipboard_files && total_bytes <= max_bytes {
                    let req = ControlMessage::RequestFileTransfer { transfer_id };
                    let tx_opt = if is_host_side {
                        self.inner
                            .read()
                            .peers
                            .get(sender_id)
                            .map(|p| p.control_tx.clone())
                    } else {
                        self.inner.read().client_control_tx.clone()
                    };
                    if let Some(tx) = tx_opt {
                        let _ = tx.send(req).await;
                    }
                }
                self.emit_snapshot().await;
            }
        }
    }

    fn start_clipboard_watcher(self: &Arc<Self>) {
        let engine = self.clone();
        let rt = tokio::runtime::Handle::current();

        self.clipboard.start_watching(move |item| {
            let (role, paused, local_id, local_name, ctrl_targets, bulk_targets) = {
                let g = engine.inner.read();
                if g.paused || g.role == DeviceRole::Stopped {
                    return;
                }
                let ctrl_targets: Vec<(Option<mpsc::Sender<BulkSendJob>>, mpsc::Sender<ControlMessage>)> =
                    match g.role {
                        DeviceRole::Host => g
                            .peers
                            .values()
                            .map(|p| (p.bulk_tx.clone(), p.control_tx.clone()))
                            .collect(),
                        DeviceRole::Client => g
                            .client_control_tx
                            .iter()
                            .map(|ctx| (g.client_bulk_tx.clone(), ctx.clone()))
                            .collect(),
                        DeviceRole::Stopped => Vec::new(),
                    };
                let has_any = !ctrl_targets.is_empty();
                (
                    g.role,
                    g.paused,
                    g.config.device_id.clone(),
                    g.config.device_name.clone(),
                    ctrl_targets,
                    has_any,
                )
            };

            if paused || role == DeviceRole::Stopped || !bulk_targets {
                return;
            }

            // Offload large PNG screenshots (> 64 KiB) to the independent BulkTransfer channel
            // so Retina screenshots never cause head-of-line blocking on mouse/keyboard frames!
            if let LocalClipboardItem::ImagePng {
                width,
                height,
                png_bytes,
                hash,
            } = item
            {
                let sz = png_bytes.len() as u64;
                engine.push_clipboard_history(ClipboardHistoryEntry {
                    id: Uuid::new_v4().to_string(),
                    timestamp: now_hms(),
                    source_device: format!("{local_name} (本机)"),
                    kind: ClipboardEntryKind::Image,
                    summary: format!("图片 {width}×{height}"),
                    size_bytes: sz,
                    transfer_id: None,
                });

                let seq = engine.clipboard_seq.fetch_add(1, Ordering::Relaxed);
                let offload = png_bytes.len() > CLIPBOARD_IMAGE_BULK_THRESHOLD;
                let eng_emit = engine.clone();
                rt.spawn(async move {
                    for (btx, ctx) in ctrl_targets {
                        if offload {
                            if let Some(tx) = btx {
                                let _ = tx
                                    .send(BulkSendJob::ClipboardImage {
                                        origin_device_id: local_id.clone(),
                                        content_hash: hash,
                                        width,
                                        height,
                                        png_bytes: png_bytes.clone(),
                                    })
                                    .await;
                                continue;
                            }
                        }
                        let _ = ctx
                            .send(ControlMessage::ClipboardSync {
                                seq,
                                origin_device_id: local_id.clone(),
                                content_hash: hash,
                                payload: ClipboardPayload::ImagePng {
                                    width,
                                    height,
                                    data: png_bytes.clone(),
                                },
                            })
                            .await;
                    }
                    eng_emit.emit_snapshot().await;
                });
                return;
            }

            let seq = engine.clipboard_seq.fetch_add(1, Ordering::Relaxed);
            let (hash, payload, history_entry) = match item {
                LocalClipboardItem::Text { text, hash } => {
                    let preview: String = text.chars().take(80).collect();
                    let sz = text.len() as u64;
                    (
                        hash,
                        ClipboardPayload::Text(text),
                        ClipboardHistoryEntry {
                            id: Uuid::new_v4().to_string(),
                            timestamp: now_hms(),
                            source_device: format!("{local_name} (本机)"),
                            kind: ClipboardEntryKind::Text,
                            summary: preview,
                            size_bytes: sz,
                            transfer_id: None,
                        },
                    )
                }
                LocalClipboardItem::ImagePng { .. } => unreachable!(),
                LocalClipboardItem::Files { paths, hash } => {
                    let Ok(entries) = collect_transfer_entries(&paths) else {
                        return;
                    };
                    if entries.is_empty() {
                        return;
                    }
                    let (offer_entries, total_bytes) = build_file_offers(&entries);
                    let transfer_id = Uuid::new_v4().to_string();
                    engine
                        .inner
                        .write()
                        .pending_offers
                        .insert(transfer_id.clone(), entries);
                    let summary = format!("{} 个文件", offer_entries.len());
                    (
                        hash,
                        ClipboardPayload::FileOffer {
                            transfer_id: transfer_id.clone(),
                            files: offer_entries,
                            total_bytes,
                        },
                        ClipboardHistoryEntry {
                            id: Uuid::new_v4().to_string(),
                            timestamp: now_hms(),
                            source_device: format!("{local_name} (本机)"),
                            kind: ClipboardEntryKind::Files,
                            summary,
                            size_bytes: total_bytes,
                            transfer_id: Some(transfer_id),
                        },
                    )
                }
            };

            engine.push_clipboard_history(history_entry);
            let msg = ControlMessage::ClipboardSync {
                seq,
                origin_device_id: local_id,
                content_hash: hash,
                payload,
            };

            let eng_emit = engine.clone();
            rt.spawn(async move {
                for (_, tx) in ctrl_targets {
                    let _ = tx.send(msg.clone()).await;
                }
                eng_emit.emit_snapshot().await;
            });
        });
    }

    fn record_transfer_progress(&self, progress: TransferProgress) {
        {
            let mut g = self.inner.write();
            if let Some(ref mut d) = g.outgoing_file_drag {
                if d.transfer_id == progress.transfer_id {
                    d.transferred_bytes = progress.transferred_bytes;
                }
            }
            if let Some(ref mut d) = g.incoming_file_drag {
                if d.transfer_id == progress.transfer_id {
                    d.transferred_bytes = progress.transferred_bytes;
                }
            }
            g.transfers
                .insert(progress.transfer_id.clone(), progress.clone());
        }
        let _ = self
            .events_tx
            .send(EngineEvent::TransferProgress(progress));
    }

    /// Manually send files/folders to a connected peer (or to Host when in Client mode).
    pub async fn send_files_to_peer(
        self: &Arc<Self>,
        target_device_id: Option<String>,
        paths: Vec<String>,
    ) -> Result<String, String> {
        let path_bufs: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        let entries =
            collect_transfer_entries(&path_bufs).map_err(|e| format!("读取文件失败: {e}"))?;
        if entries.is_empty() {
            return Err("未选择有效文件".to_string());
        }

        let transfer_id = Uuid::new_v4().to_string();
        let (bulk_tx, peer_name) = {
            let g = self.inner.read();
            match g.role {
                DeviceRole::Host => {
                    let peer = if let Some(id) = target_device_id.as_deref() {
                        g.peers.get(id)
                    } else {
                        g.peers.values().next()
                    }
                    .ok_or_else(|| "未找到目标已连接设备".to_string())?;
                    let tx = peer
                        .bulk_tx
                        .clone()
                        .ok_or_else(|| "该设备的文件传输通道尚未就绪".to_string())?;
                    (tx, peer.identity.device_name.clone())
                }
                DeviceRole::Client => {
                    let tx = g
                        .client_bulk_tx
                        .clone()
                        .ok_or_else(|| "尚未连接到主控端的文件传输通道".to_string())?;
                    let name = g
                        .client_connected_host
                        .clone()
                        .unwrap_or_else(|| "主控端".to_string());
                    (tx, name)
                }
                DeviceRole::Stopped => return Err("请先启动主控或被控模式".to_string()),
            }
        };

        let total_bytes: u64 = entries.iter().map(|(_, _, sz)| *sz).sum();
        let total_files = entries.len() as u32;
        self.record_transfer_progress(TransferProgress {
            transfer_id: transfer_id.clone(),
            peer_name: peer_name.clone(),
            direction: TransferDirection::Send,
            status: TransferStatus::InProgress,
            current_file: entries[0].0.clone(),
            completed_files: 0,
            total_files,
            transferred_bytes: 0,
            total_bytes,
            saved_paths: Vec::new(),
            error: None,
        });

        bulk_tx
            .send(BulkSendJob::Files {
                transfer_id: transfer_id.clone(),
                entries,
                drop_behavior: FileDropBehavior::SaveOnly,
            })
            .await
            .map_err(|_| "文件发送队列已关闭".to_string())?;

        self.push_log(
            "info",
            format!("开始向 {peer_name} 发送 {total_files} 个文件"),
        );
        self.emit_snapshot().await;
        Ok(transfer_id)
    }

    pub async fn set_paused(self: &Arc<Self>, paused: bool) {
        self.paused_atomic.store(paused, Ordering::Release);
        self.bump_hot_version();
        let mut release_tx = None;
        let mut cancel_drag = None;
        let cap_screen = {
            let mut g = self.inner.write();
            g.paused = paused;
            if paused {
                if let ActiveTarget::Remote { device_id, .. } = &g.active_target {
                    release_tx = g.peers.get(device_id).map(|p| p.control_tx.clone());
                }
                cancel_drag = g.outgoing_file_drag.take().map(|d| d.transfer_id);
                g.active_target = ActiveTarget::Local;
            }
            (g.capture_handle.clone(), g.local_screen.clone())
        };
        if paused {
            if let Some(cap) = cap_screen.0 {
                cap.exit_remote_mode(
                    cap_screen.1.virtual_x + cap_screen.1.virtual_width / 2,
                    cap_screen.1.virtual_y + cap_screen.1.virtual_height / 2,
                );
            }
            if let Some(tx) = release_tx {
                if let Some(transfer_id) = cancel_drag {
                    let _ = tx
                        .send(ControlMessage::FileDragCancel { transfer_id })
                        .await;
                }
                let _ = tx.send(ControlMessage::Input(InputEvent::ReleaseAll)).await;
                let _ = tx.send(ControlMessage::Leave).await;
            }
            self.push_log("info", "已暂停键鼠与剪贴板共享");
        } else {
            self.push_log("info", "已恢复键鼠与剪贴板共享");
        }
        self.emit_snapshot().await;
    }

    pub async fn force_release_focus(self: &Arc<Self>) {
        self.bump_hot_version();
        let (release_tx, cancel_drag, cap, screen) = {
            let mut g = self.inner.write();
            let tx = match &g.active_target {
                ActiveTarget::Remote { device_id, .. } => {
                    g.peers.get(device_id).map(|p| p.control_tx.clone())
                }
                ActiveTarget::Local => None,
            };
            let drag = g.outgoing_file_drag.take().map(|d| d.transfer_id);
            g.active_target = ActiveTarget::Local;
            (tx, drag, g.capture_handle.clone(), g.local_screen.clone())
        };
        if let Some(cap) = cap {
            cap.exit_remote_mode(
                screen.virtual_x + screen.virtual_width / 2,
                screen.virtual_y + screen.virtual_height / 2,
            );
        }
        if let Some(tx) = release_tx {
            if let Some(transfer_id) = cancel_drag {
                let _ = tx
                    .send(ControlMessage::FileDragCancel { transfer_id })
                    .await;
            }
            let _ = tx.send(ControlMessage::Input(InputEvent::ReleaseAll)).await;
            let _ = tx.send(ControlMessage::Leave).await;
        }
        self.push_log("info", "已手动将焦点释放回本机");
        self.broadcast_topology_sync();
        self.emit_snapshot().await;
    }

    pub async fn set_peer_position(
        self: &Arc<Self>,
        device_id: String,
        pos: GridPos,
    ) -> Result<(), String> {
        let role = self.inner.read().role;
        if role == DeviceRole::Client {
            let tx = self
                .inner
                .read()
                .client_control_tx
                .clone()
                .ok_or_else(|| "尚未连接到主控端".to_string())?;
            tx.send(ControlMessage::RequestMoveDevice {
                device_id,
                grid_x: pos.x,
                grid_y: pos.y,
            })
            .await
            .map_err(|_| "同步布局请求发送失败".to_string())?;
            return Ok(());
        }

        {
            let mut g = self.inner.write();
            let resolved_id = if device_id == g.config.device_id || device_id == HOST_NODE_ID {
                HOST_NODE_ID.to_string()
            } else {
                device_id.clone()
            };
            if g.topology.set_device_position(&resolved_id, pos).is_none() {
                return Err("目标位置超出 5×3 网格范围".to_string());
            }
            g.config.peer_positions = g.topology.all_positions();
            let _ = g.config.save();
        }
        self.bump_hot_version();
        self.sync_connected_edges();
        self.broadcast_topology_sync();
        self.push_log("info", format!("已调整屏幕拓扑位置至 ({}, {})", pos.x, pos.y));
        self.emit_snapshot().await;
        Ok(())
    }

    pub async fn disconnect_peer(self: &Arc<Self>, device_id: String) {
        let name = self
            .inner
            .read()
            .peers
            .get(&device_id)
            .map(|p| p.identity.device_name.clone())
            .unwrap_or_else(|| device_id.clone());
        self.remove_peer_and_recover_focus(&device_id, &name).await;
    }

    pub async fn update_config(self: &Arc<Self>, mut new_cfg: AppConfig) -> Result<(), String> {
        {
            let mut g = self.inner.write();
            // Preserve immutable identity & remembered positions if empty.
            new_cfg.device_id = g.config.device_id.clone();
            if new_cfg.peer_positions.is_empty() {
                new_cfg.peer_positions = g.config.peer_positions.clone();
            }
            new_cfg
                .save()
                .map_err(|e| format!("保存配置失败: {e}"))?;
            g.config = new_cfg.clone();
        }
        self.bump_hot_version();
        self.clipboard.update_options(ClipboardOptions {
            sync_text: new_cfg.clipboard_sync_text,
            sync_image: new_cfg.clipboard_sync_image,
            sync_files: new_cfg.clipboard_sync_files,
            ..Default::default()
        });
        self.refresh_beacon();
        self.emit_snapshot().await;
        Ok(())
    }

    pub fn minimize_to_tray_on_close(&self) -> bool {
        self.inner.read().config.minimize_to_tray_on_close
    }

    pub fn saved_theme(&self) -> String {
        self.inner.read().config.theme.clone()
    }

    pub async fn regenerate_pin(self: &Arc<Self>) -> String {
        let pin = generate_pin();
        {
            let mut g = self.inner.write();
            g.config.pin = pin.clone();
            let _ = g.config.save();
        }
        self.push_log("info", "已重新生成 6 位配对 PIN 码");
        self.emit_snapshot().await;
        pin
    }
}

/// Collapse received nested file paths back into their top-level files/folders inside `dest_dir`
/// so dragging a folder across screens places the intact folder onto Desktop or clipboard.
fn resolve_top_level_paths(dest_dir: &Path, saved_paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for path in saved_paths {
        let top = if let Ok(rel) = path.strip_prefix(dest_dir) {
            if let Some(first) = rel.components().next() {
                dest_dir.join(first.as_os_str())
            } else {
                path.clone()
            }
        } else {
            path.clone()
        };
        if seen.insert(top.clone()) {
            out.push(top);
        }
    }
    out
}

fn deduplicate_desktop_path(dest: &Path) -> PathBuf {
    if !dest.exists() {
        return dest.to_path_buf();
    }
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let ext = dest
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for idx in 1..10_000 {
        let candidate = parent.join(format!("{stem} ({idx}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dest.to_path_buf()
}

fn copy_entry_to_desktop(src: &Path, desktop: &Path) -> std::io::Result<PathBuf> {
    let name = src
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing file name"))?;
    let target = deduplicate_desktop_path(&desktop.join(name));
    if src.is_dir() {
        copy_dir_recursive(src, &target)?;
    } else {
        std::fs::copy(src, &target)?;
    }
    Ok(target)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        if sp.is_dir() {
            copy_dir_recursive(&sp, &dp)?;
        } else {
            std::fs::copy(&sp, &dp)?;
        }
    }
    Ok(())
}
