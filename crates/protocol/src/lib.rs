pub mod keycode;

pub use keycode::KeyCode;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PROTOCOL_VERSION: u16 = 1;
pub const DEFAULT_PORT: u16 = 24800;
pub const DISCOVERY_PORT: u16 = 24801;
pub const MAX_FRAME_SIZE: usize = 32 * 1024 * 1024; // 32 MiB
pub const FILE_CHUNK_SIZE: usize = 256 * 1024; // 256 KiB

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("frame size {0} exceeds maximum allowed {MAX_FRAME_SIZE}")]
    FrameTooLarge(usize),
    #[error("serialization error: {0}")]
    Serialization(#[from] bincode::Error),
    #[error("protocol version mismatch: local={local}, remote={remote}")]
    VersionMismatch { local: u16, remote: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OsKind {
    Windows,
    MacOS,
    Linux,
    Unknown,
}

impl OsKind {
    pub fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            OsKind::Windows
        }
        #[cfg(target_os = "macos")]
        {
            OsKind::MacOS
        }
        #[cfg(target_os = "linux")]
        {
            OsKind::Linux
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            OsKind::Unknown
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            OsKind::Windows => "Windows",
            OsKind::MacOS => "macOS",
            OsKind::Linux => "Linux",
            OsKind::Unknown => "Unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub fn opposite(self) -> Self {
        match self {
            Edge::Left => Edge::Right,
            Edge::Right => Edge::Left,
            Edge::Top => Edge::Bottom,
            Edge::Bottom => Edge::Top,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceRole {
    Stopped,
    Host,
    Client,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale_factor: f32,
    pub is_primary: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenInfo {
    pub virtual_x: i32,
    pub virtual_y: i32,
    pub virtual_width: i32,
    pub virtual_height: i32,
    pub monitors: Vec<MonitorRect>,
}

impl Default for ScreenInfo {
    fn default() -> Self {
        Self {
            virtual_x: 0,
            virtual_y: 0,
            virtual_width: 1920,
            virtual_height: 1080,
            monitors: vec![MonitorRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_factor: 1.0,
                is_primary: true,
            }],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelKind {
    ControlInput = 1,
    BulkTransfer = 2,
    Desktop = 3,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceIdentity {
    pub device_id: String,
    pub device_name: String,
    pub os: OsKind,
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandshakeClientHello {
    pub protocol_version: u16,
    pub channel: ChannelKind,
    pub identity: DeviceIdentity,
    pub screen: ScreenInfo,
    pub ephemeral_pub: [u8; 32],
    pub client_nonce: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandshakeServerHello {
    pub protocol_version: u16,
    pub identity: DeviceIdentity,
    pub screen: ScreenInfo,
    pub ephemeral_pub: [u8; 32],
    pub server_nonce: [u8; 32],
    pub server_proof: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandshakeClientFinish {
    pub client_proof: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandshakeAck {
    pub accepted: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    MouseMoveRel { dx: i32, dy: i32 },
    MouseMoveAbs { norm_x: f32, norm_y: f32 },
    MouseButton { button: MouseButton, pressed: bool },
    MouseWheel { dx: i32, dy: i32 },
    Key { code: KeyCode, pressed: bool },
    ReleaseAll,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOfferEntry {
    pub relative_path: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClipboardPayload {
    Text(String),
    ImagePng {
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
    FileOffer {
        transfer_id: String,
        files: Vec<FileOfferEntry>,
        total_bytes: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopologyDeviceSnapshot {
    pub device_id: String,
    pub device_name: String,
    pub os: OsKind,
    pub ip: String,
    pub fingerprint: String,
    pub screen: ScreenInfo,
    pub grid_x: i32,
    pub grid_y: i32,
    pub is_host: bool,
    pub rtt_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HandoffKind {
    Url,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamQuality {
    /// Keep bincode's v1 discriminant 0 unused. Never capture or deliver these frames.
    #[doc(hidden)]
    Reserved,
    PipLive,
    SidecarHd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropTargetKind {
    /// Directly over the OS Desktop wallpaper/icons -> copy straight into Desktop folder.
    Desktop,
    /// Directly over an open file manager window (Finder / File Explorer / Linux FM) with a resolved folder path.
    Directory,
    /// Directly over another app window (WeChat, Chrome, VS Code, etc.) -> focus + clipboard + paste.
    AppWindow,
    /// Fallback when no specific writable folder or target app could be resolved.
    ReceiveDir,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropTargetInfo {
    pub kind: DropTargetKind,
    pub directory_path: Option<String>,
    pub display_label: String,
    pub app_name: String,
}

impl Default for DropTargetInfo {
    fn default() -> Self {
        Self {
            kind: DropTargetKind::ReceiveDir,
            directory_path: None,
            display_label: "接收目录".to_string(),
            app_name: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ControlMessage {
    ScreenUpdate(ScreenInfo),
    TopologySync {
        devices: Vec<TopologyDeviceSnapshot>,
        active_focus_device_id: String,
    },
    RequestMoveDevice {
        device_id: String,
        grid_x: i32,
        grid_y: i32,
    },
    Enter {
        edge: Edge,
        normalized_pos: f32,
    },
    Leave,
    Input(InputEvent),
    FileDragStart {
        transfer_id: String,
        files: Vec<FileOfferEntry>,
        total_bytes: u64,
        edge: Edge,
        normalized_pos: f32,
    },
    FileDragDrop {
        transfer_id: String,
    },
    FileDragCancel {
        transfer_id: String,
    },
    ClipboardSync {
        seq: u64,
        origin_device_id: String,
        content_hash: [u8; 32],
        payload: ClipboardPayload,
    },
    RequestFileTransfer {
        transfer_id: String,
    },
    Ping {
        timestamp_ms: u64,
    },
    Pong {
        timestamp_ms: u64,
    },
    Disconnect {
        reason: String,
    },
    /// Advertise peer hardware capabilities and primary MAC address for Wake-on-LAN.
    PeerInfo {
        mac_address: Option<String>,
        // Protocol v1 includes a capability bit here. Always send false.
        reserved: bool,
        virtual_display_supported: bool,
    },
    /// Lock the remote OS desktop/screen immediately (Sync Lock).
    LockScreen,
    /// Cross-OS Handoff: open a URL in the remote default browser or transfer text context.
    HandoffOpen {
        kind: HandoffKind,
        content: String,
        from_device: String,
    },
    /// Preserve the v1 discriminant and payload so older peers remain decodable.
    #[doc(hidden)]
    Reserved17(bool),
    /// Start or stop picture-in-picture streaming.
    ScreenStreamControl {
        enabled: bool,
        quality: StreamQuality,
        monitor_index: Option<u32>,
    },
    /// Request or dismiss a Cross-OS Sidecar extended display viewer on Client.
    SidecarControl {
        enabled: bool,
        width: u32,
        height: u32,
        fps: u32,
    },
    /// Trigger a visual Cursor Sonar pulse on the remote screen.
    SonarPing {
        norm_x: f32,
        norm_y: f32,
    },
    /// Input event routed from a Client's Sidecar window back onto the Host's streamed display.
    SidecarInput {
        monitor_index: u32,
        event: InputEvent,
    },
    /// Live notification of whether a Client's OS input injector has required OS permissions
    /// (e.g. macOS Accessibility) so Host never traps the cursor into an unauthorized Client.
    PermissionStatus {
        inject_ready: bool,
    },
    /// Client -> Host live update of the hovered drop destination (folder / Desktop / app window)
    /// during an active cross-screen file drag.
    FileDragTargetUpdate {
        transfer_id: String,
        target: DropTargetInfo,
    },
    /// Client -> Host final delivery confirmation after a cross-screen file drop completes
    /// (or falls back), so Host can display an unmistakable completion toast with the exact destination.
    FileDragResult {
        transfer_id: String,
        success: bool,
        file_count: u32,
        summary: String,
        target_kind: DropTargetKind,
        destination_label: String,
        destination_path: Option<String>,
        note: Option<String>,
    },
    /// Host -> Client: trigger local free-region screenshot overlay (`#snip`) on the focused peer.
    SnipStart,
    /// Host -> Client: user released the physical mouse button while carrying a cross-screen Pin,
    /// anchoring the floating Pin at its current cursor position.
    PinCarryDrop {
        pin_id: String,
    },
    /// Host -> Client: Host's cursor is pushing against a connected screen edge while the Left
    /// Mouse Button is held down, probing whether Client is actively dragging a Pin or OS files.
    EdgeDragProbe {
        edge: Edge,
        normalized_pos: f32,
    },
    DesktopStatus(DesktopStatus),
    DesktopStream(Option<[u8; 32]>),
    /// Host -> Client multi-display headless stream request (Desktop v5).
    /// `count` is the number of spatially-ordered displays (`1..=4`) to stream concurrently.
    /// Stopping always uses `ControlMessage::DesktopStream(None)`.
    DesktopStreamMulti {
        key: [u8; 32],
        count: u8,
    },
    /// Client -> Host notification that Windows UIPI blocked input injection because the
    /// remote foreground window (e.g. Task Manager) is running elevated while Client is not.
    /// Only sent when peer advertises `uipi_notice_capable` in its handshake nonce.
    InputBlockedByUipi,
}

/// Desktop video is negotiated separately from PiP and Sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopStatus {
    #[default]
    Unsupported,
    NoDisplay,
    NeedsConsent,
    Ready,
    Paused,
}

#[derive(Serialize, Deserialize)]
pub struct DesktopFrame {
    pub width: u32,
    pub height: u32,
    pub cursor: Option<(f32, f32)>,
    pub jpeg: Vec<u8>,
}

/// Host -> Client capability & resolution negotiation sent on `ChannelKind::Desktop` after v2 mutual proof.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopStreamConfig {
    /// True when the Host viewer supports WebCodecs H.264 Annex-B decoding.
    pub supports_h264: bool,
    /// Host display physical pixel ceiling (up to 3840x2160) so native resolution is preserved when it fits.
    pub max_width: u32,
    pub max_height: u32,
    pub target_fps: u8,
}

/// OS cursor appearance sampled on the Windows workstation so the Host can mirror the exact
/// native hardware cursor shape (arrow, I-beam text caret, hand pointer, resize arrows, custom).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesktopCursorShape {
    Default,
    Text,
    Pointer,
    Crosshair,
    Wait,
    Progress,
    Move,
    NsResize,
    EwResize,
    NwseResize,
    NeswResize,
    NotAllowed,
    Help,
    Hidden,
    Custom {
        hotspot_x: u16,
        hotspot_y: u16,
        width: u16,
        height: u16,
        png: Vec<u8>,
    },
}

/// Client -> Host continuous video / sharp-still packets on Desktop Stream v2+.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DesktopPacket {
    /// Zero-B-frame Annex-B H.264 access unit (IDR keyframes always carry SPS+PPS).
    H264 {
        seq: u64,
        width: u32,
        height: u32,
        timestamp_us: u64,
        is_keyframe: bool,
        cursor: Option<(f32, f32)>,
        data: Vec<u8>,
    },
    /// Native-resolution 4:4:4 sharp JPEG (post-motion text sharpening or non-H.264 fallback).
    Jpeg {
        seq: u64,
        width: u32,
        height: u32,
        is_still_refresh: bool,
        cursor: Option<(f32, f32)>,
        data: Vec<u8>,
    },
    /// Lightweight keepalive & cursor update when the desktop is completely static.
    Heartbeat {
        seq: u64,
        cursor: Option<(f32, f32)>,
    },
    /// Lossless PNG or near-lossless 4:4:4 image patch (full-screen or dirty-rect region)
    /// drawn directly onto `(x, y, width, height)` of a `frame_w x frame_h` canvas (Desktop v3).
    Patch {
        seq: u64,
        frame_w: u32,
        frame_h: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        is_png: bool,
        cursor: Option<(f32, f32)>,
        data: Vec<u8>,
    },
    /// Real-time OS cursor shape update (Desktop v4) so Host's native hardware cursor changes
    /// instantly to I-beam, hand, resize arrows, or custom app cursors.
    CursorShape {
        seq: u64,
        shape: DesktopCursorShape,
    },
}

/// Host -> Client full-duplex upstream feedback on Desktop Stream v2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesktopFeedback {
    Ack { seq: u64 },
    RequestKeyFrame,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileDropBehavior {
    SaveOnly,
    SetClipboard,
    CrossScreenDrop,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BulkMessage {
    FileHeader {
        transfer_id: String,
        file_index: u32,
        total_files: u32,
        relative_path: String,
        size: u64,
        drop_behavior: FileDropBehavior,
    },
    FileChunk {
        transfer_id: String,
        file_index: u32,
        offset: u64,
        data: Vec<u8>,
    },
    FileFinish {
        transfer_id: String,
        file_index: u32,
        sha256: [u8; 32],
    },
    TransferComplete {
        transfer_id: String,
    },
    TransferCancel {
        transfer_id: String,
        reason: String,
    },
    ClipboardImageBulk {
        origin_device_id: String,
        content_hash: [u8; 32],
        width: u32,
        height: u32,
        png_bytes: Vec<u8>,
    },
    ScreenFrame {
        device_id: String,
        monitor_index: u32,
        width: u32,
        height: u32,
        quality: StreamQuality,
        jpeg_bytes: Vec<u8>,
    },
    /// Transfer a floating sticky Pin image (either via 1-click "Pin to Peer" or live drag-to-edge handoff).
    PinImage {
        pin_id: String,
        /// Optional final destination peer ID when relayed through Host (Client A -> Host -> Client B).
        target_device_id: Option<String>,
        origin_device_name: String,
        logical_width: u32,
        logical_height: u32,
        scale: f32,
        opacity: f32,
        /// Screen edge on the RECEIVER where the Pin entered (e.g. Left if dragged off sender's Right).
        entry_edge: Option<Edge>,
        /// Normalized coordinate along `entry_edge` (`0.0..=1.0`).
        normalized_pos: f32,
        /// When true, receiver spawns the Pin attached to the live cursor until mouse-up / click.
        carry_mode: bool,
        png_bytes: Vec<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryBeacon {
    pub protocol_version: u16,
    pub device_id: String,
    pub device_name: String,
    pub os: OsKind,
    pub role: DeviceRole,
    pub port: u16,
    pub fingerprint: String,
    pub screen_width: i32,
    pub screen_height: i32,
}

pub fn encode_message<T: Serialize>(msg: &T) -> Result<Vec<u8>, ProtocolError> {
    let bytes = bincode::serialize(msg)?;
    if bytes.len() > MAX_FRAME_SIZE {
        return Err(ProtocolError::FrameTooLarge(bytes.len()));
    }
    Ok(bytes)
}

/// Serialize `msg` directly into `out` (appending to existing prefix bytes) with zero intermediate Vec.
pub fn encode_message_into<T: Serialize>(msg: &T, out: &mut Vec<u8>) -> Result<usize, ProtocolError> {
    let start = out.len();
    bincode::serialize_into(&mut *out, msg)?;
    let written = out.len() - start;
    if written > MAX_FRAME_SIZE {
        out.truncate(start);
        return Err(ProtocolError::FrameTooLarge(written));
    }
    Ok(written)
}

pub fn decode_message<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, ProtocolError> {
    if bytes.len() > MAX_FRAME_SIZE {
        return Err(ProtocolError::FrameTooLarge(bytes.len()));
    }
    Ok(bincode::deserialize(bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_retired_slots_do_not_renumber_screen_streams() {
        let legacy_info = [14, 0, 0, 0, 0, 1, 0];
        assert!(matches!(
            decode_message::<ControlMessage>(&legacy_info).unwrap(),
            ControlMessage::PeerInfo { virtual_display_supported: false, .. }
        ));
        assert_eq!(
            decode_message::<ControlMessage>(&[17, 0, 0, 0, 1]).unwrap(),
            ControlMessage::Reserved17(true)
        );
        let message = ControlMessage::ScreenStreamControl {
            enabled: true,
            quality: StreamQuality::PipLive,
            monitor_index: None,
        };
        assert_eq!(encode_message(&message).unwrap(), [18, 0, 0, 0, 1, 1, 0, 0, 0, 0]);
        assert_eq!(encode_message(&StreamQuality::SidecarHd).unwrap(), [2, 0, 0, 0]);
        assert_eq!(decode_message::<StreamQuality>(&[0; 4]).unwrap(), StreamQuality::Reserved);
    }

    #[test]
    fn windows_scancode_roundtrip() {
        let keys = [
            KeyCode::KeyA,
            KeyCode::KeyZ,
            KeyCode::Enter,
            KeyCode::Escape,
            KeyCode::ControlLeft,
            KeyCode::ControlRight,
            KeyCode::MetaLeft,
            KeyCode::ArrowUp,
            KeyCode::ArrowRight,
            KeyCode::Delete,
            KeyCode::F12,
        ];
        for k in keys {
            let (sc, ext) = k.to_windows_scancode().expect("mapped");
            let back = KeyCode::from_windows_scancode(sc, ext);
            assert_eq!(k, back);
        }
    }

    #[test]
    fn macos_and_linux_keycode_roundtrip() {
        let keys = [
            KeyCode::KeyA,
            KeyCode::KeyC,
            KeyCode::KeyV,
            KeyCode::Space,
            KeyCode::Tab,
            KeyCode::ShiftLeft,
            KeyCode::MetaLeft,
            KeyCode::ArrowDown,
            KeyCode::F5,
        ];
        for k in keys {
            let mac = k.to_macos_keycode().expect("mac mapped");
            assert_eq!(KeyCode::from_macos_keycode(mac), k);
            let ev = k.to_linux_evdev().expect("evdev mapped");
            assert_eq!(KeyCode::from_linux_evdev(ev), k);
        }
    }

    #[test]
    fn control_message_roundtrip() {
        let msg = ControlMessage::Input(InputEvent::MouseMoveRel { dx: -14, dy: 27 });
        let raw = encode_message(&msg).unwrap();
        let decoded: ControlMessage = decode_message(&raw).unwrap();
        assert_eq!(msg, decoded);
    }

    #[test]
    fn edge_opposites() {
        assert_eq!(Edge::Left.opposite(), Edge::Right);
        assert_eq!(Edge::Right.opposite(), Edge::Left);
        assert_eq!(Edge::Top.opposite(), Edge::Bottom);
        assert_eq!(Edge::Bottom.opposite(), Edge::Top);
    }

    #[test]
    fn cross_os_modifier_swaps_are_symmetric() {
        assert_eq!(KeyCode::ControlLeft.swap_ctrl_meta(), KeyCode::MetaLeft);
        assert_eq!(KeyCode::MetaLeft.swap_ctrl_meta(), KeyCode::ControlLeft);
        assert_eq!(KeyCode::AltLeft.swap_ctrl_meta(), KeyCode::AltLeft);

        assert_eq!(KeyCode::AltLeft.swap_alt_meta(), KeyCode::MetaLeft);
        assert_eq!(KeyCode::MetaLeft.swap_alt_meta(), KeyCode::AltLeft);
        assert_eq!(KeyCode::ControlLeft.swap_alt_meta(), KeyCode::ControlLeft);
    }

    #[test]
    fn snip_and_pin_messages_roundtrip() {
        let ctrl = ControlMessage::PinCarryDrop {
            pin_id: "pin-123".into(),
        };
        let raw = encode_message(&ctrl).unwrap();
        assert_eq!(decode_message::<ControlMessage>(&raw).unwrap(), ctrl);

        let snip = ControlMessage::SnipStart;
        let raw_snip = encode_message(&snip).unwrap();
        assert_eq!(decode_message::<ControlMessage>(&raw_snip).unwrap(), snip);

        let probe = ControlMessage::EdgeDragProbe {
            edge: Edge::Left,
            normalized_pos: 0.48,
        };
        let raw_probe = encode_message(&probe).unwrap();
        assert_eq!(decode_message::<ControlMessage>(&raw_probe).unwrap(), probe);

        let bulk = BulkMessage::PinImage {
            pin_id: "pin-123".into(),
            target_device_id: Some("dev-b".into()),
            origin_device_name: "MacBook".into(),
            logical_width: 420,
            logical_height: 260,
            scale: 1.25,
            opacity: 0.9,
            entry_edge: Some(Edge::Left),
            normalized_pos: 0.42,
            carry_mode: true,
            png_bytes: vec![137, 80, 78, 71, 13, 10, 26, 10],
        };
        let raw_bulk = encode_message(&bulk).unwrap();
        assert_eq!(decode_message::<BulkMessage>(&raw_bulk).unwrap(), bulk);
    }

    #[test]
    fn uipi_blocked_control_message_appended_without_renumbering() {
        let multi = ControlMessage::DesktopStreamMulti {
            key: [7u8; 32],
            count: 2,
        };
        let raw_multi = encode_message(&multi).unwrap();
        assert_eq!(&raw_multi[..4], &30u32.to_le_bytes());
        assert_eq!(decode_message::<ControlMessage>(&raw_multi).unwrap(), multi);

        let uipi = ControlMessage::InputBlockedByUipi;
        let raw_uipi = encode_message(&uipi).unwrap();
        assert_eq!(raw_uipi, 31u32.to_le_bytes());
        assert_eq!(decode_message::<ControlMessage>(&raw_uipi).unwrap(), uipi);
    }
}
